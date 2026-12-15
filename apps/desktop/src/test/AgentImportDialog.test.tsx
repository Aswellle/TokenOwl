import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AgentImportDialog } from "../features/dashboard/components/AgentImportDialog";
import type {
  AgentImportCandidateView,
  AgentImportPreview,
  DashboardBridge,
} from "../types";

function candidate(
  overrides: Partial<AgentImportCandidateView> = {},
): AgentImportCandidateView {
  return {
    candidateId: "c1",
    sourceId: "claude-code",
    sourceName: "Claude Code",
    agentKind: "claude-code",
    label: "Relay",
    providerName: "Custom",
    suggestedProviderId: "generic.openai_compatible",
    safeBaseHost: "relay.example.com",
    protocol: "anthropic",
    agentWireMode: "messages",
    models: ["claude-sonnet"],
    credentialState: "present",
    status: "new",
    matchedAccountLabel: null,
    reasonCode: null,
    warnings: [],
    selectedByDefault: true,
    ...overrides,
  };
}

function preview(candidates: AgentImportCandidateView[]): AgentImportPreview {
  return {
    generatedAt: 1,
    expiresAt: 121,
    sources: [
      {
        id: "claude-code",
        name: "Claude Code",
        detected: true,
        state: "ready",
        candidateCount: candidates.length,
        errorCode: null,
        notices: [],
      },
    ],
    candidates,
  };
}

function makeBridge(overrides: Partial<DashboardBridge> = {}): DashboardBridge {
  return {
    previewAgentImport: vi.fn(async () => preview([candidate()])),
    agentImportLanConsent: vi.fn(async () => null),
    commitAgentImport: vi.fn(async () => []),
    getMagpieSettings: vi.fn(async () => ({ enabled: false, baseUrl: null, ledgerDetected: false })),
    setMagpieSettings: vi.fn(async (enabled: boolean, baseUrl: string | null) => ({ enabled, baseUrl, ledgerDetected: false })),
    syncMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "ledger" as const, cursor: null })),
    clearMagpie: vi.fn(async () => 0),
    magpieActivity: vi.fn(async () => ({ from: 0, to: 0, requestCount: 0, inputTokens: 0, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, costEstimate: null, currency: null, lastEventAt: null, cursor: null, days: [] })),
    ...overrides,
  } as unknown as DashboardBridge;
}

describe("AgentImportDialog", () => {
  it("previews candidates and commits only the user's selection", async () => {
    const created = [
      {
        candidateId: "c1",
        sourceId: "claude-code",
        label: "Relay",
        outcome: "created" as const,
        accountId: "account-1",
        errorCode: null,
      },
    ];
    const bridge = makeBridge({
      previewAgentImport: vi.fn(async () =>
        preview([
          candidate(),
          candidate({
            candidateId: "c2",
            label: "Existing",
            status: "already_exists",
            selectedByDefault: false,
          }),
        ]),
      ),
      commitAgentImport: vi.fn(async () => created),
    });
    const onImported = vi.fn();
    render(<AgentImportDialog bridge={bridge} onClose={vi.fn()} onImported={onImported} />);

    expect(await screen.findByText("Relay")).toBeInTheDocument();
    expect(screen.getByText("已选择 1 项")).toBeInTheDocument();
    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes[0]).toBeChecked();
    expect(checkboxes[1]).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "导入所选" }));
    await waitFor(() =>
      expect(bridge.commitAgentImport).toHaveBeenCalledWith([
        { candidateId: "c1", label: "Relay" },
      ]),
    );
    expect(await screen.findByText("已导入")).toBeInTheDocument();
    expect(onImported).toHaveBeenCalledOnce();
  });

  it("retries a LAN failure with the one-time consent token", async () => {
    const bridge = makeBridge({
      agentImportLanConsent: vi.fn(async () => "consent-token"),
      commitAgentImport: vi
        .fn()
        .mockResolvedValueOnce([
          {
            candidateId: "c1",
            sourceId: "claude-code",
            label: "Relay",
            outcome: "failed",
            accountId: null,
            errorCode: "LAN_CONSENT_REQUIRED",
          },
        ])
        .mockResolvedValueOnce([
          {
            candidateId: "c1",
            sourceId: "claude-code",
            label: "Relay",
            outcome: "created",
            accountId: "account-1",
            errorCode: null,
          },
        ]),
    });
    render(<AgentImportDialog bridge={bridge} onClose={vi.fn()} onImported={vi.fn()} />);

    expect(await screen.findByText("Relay")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "导入所选" }));

    const retry = await screen.findByRole("button", { name: "确认局域网并重试" });
    fireEvent.click(retry);

    await waitFor(() =>
      expect(bridge.commitAgentImport).toHaveBeenLastCalledWith([
        { candidateId: "c1", label: "Relay", lanConsentToken: "consent-token" },
      ]),
    );
    expect(bridge.agentImportLanConsent).toHaveBeenCalledWith("c1");
  });

  it("explains an empty scan instead of showing a blank dialog", async () => {
    const bridge = makeBridge({
      previewAgentImport: vi.fn(async () => preview([])),
    });
    render(<AgentImportDialog bridge={bridge} onClose={vi.fn()} onImported={vi.fn()} />);

    expect(await screen.findByText("没有发现可导入的供应商配置。")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导入所选" })).toBeDisabled();
  });
});
