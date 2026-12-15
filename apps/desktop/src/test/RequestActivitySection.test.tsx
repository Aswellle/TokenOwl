import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { RequestActivitySection } from "../features/dashboard/components/RequestActivitySection";
import type { DashboardBridge, MagpieActivity } from "../types";

function activity(overrides: Partial<MagpieActivity> = {}): MagpieActivity {
  return {
    from: 0,
    to: 100,
    requestCount: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    costEstimate: null,
    currency: null,
    lastEventAt: null,
    cursor: null,
    days: [],
    ...overrides,
  };
}

function makeBridge(overrides: Partial<DashboardBridge> = {}): DashboardBridge {
  return {
    getMagpieSettings: vi.fn(async () => ({ enabled: false, baseUrl: null, ledgerDetected: false })),
    setMagpieSettings: vi.fn(async (enabled: boolean, baseUrl: string | null) => ({
      enabled,
      baseUrl,
    })),
    syncMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "ledger" as const, cursor: null })),
    clearMagpie: vi.fn(async () => 0),
    magpieActivity: vi.fn(async () => activity()),
    ...overrides,
  } as unknown as DashboardBridge;
}

describe("RequestActivitySection", () => {
  it("keeps Magpie off until the user enables and saves a loopback address", async () => {
    const bridge = makeBridge();
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    const toggle = await screen.findByRole("checkbox", { name: /启用 Magpie/ });
    expect(toggle).not.toBeChecked();
    fireEvent.click(toggle);
    const address = screen.getByLabelText(/Magpie HTTP 地址/);
    fireEvent.change(address, { target: { value: "http://127.0.0.1:8787" } });
    fireEvent.click(screen.getByRole("button", { name: "保存设置" }));

    await waitFor(() =>
      expect(bridge.setMagpieSettings).toHaveBeenCalledWith(
        true,
        "http://127.0.0.1:8787",
      ),
    );
    expect(await screen.findByText("Magpie 设置已保存。")).toBeInTheDocument();
  });

  it("clears the stored ledger only after confirmation", async () => {
    const bridge = makeBridge({
      getMagpieSettings: vi.fn(async () => ({
        enabled: true,
        baseUrl: null,
        ledgerDetected: true,
      })),
      magpieActivity: vi
        .fn()
        .mockResolvedValueOnce(activity({ requestCount: 3, cursor: "c1" }))
        .mockResolvedValue(activity()),
      clearMagpie: vi.fn(async () => 3),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    fireEvent.click(await screen.findByRole("button", { name: "清除账本数据" }));
    expect(bridge.clearMagpie).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "确认清除" }));

    await waitFor(() => expect(bridge.clearMagpie).toHaveBeenCalledOnce());
    expect(await screen.findByText("已清除 3 条 Magpie 请求记录。")).toBeInTheDocument();
  });

  it("shows gateway request totals separately after a sync", async () => {
    const bridge = makeBridge({
      getMagpieSettings: vi.fn(async () => ({
        enabled: true,
        baseUrl: null,
        ledgerDetected: true,
      })),
      magpieActivity: vi
        .fn()
        .mockResolvedValueOnce(activity())
        .mockResolvedValue(
          activity({
            requestCount: 2,
            inputTokens: 1500,
            outputTokens: 300,
            cacheReadTokens: 40,
            cacheWriteTokens: 5,
          }),
        ),
      syncMagpie: vi.fn(async () => ({ applied: 2, pages: 1, mode: "ledger" as const, cursor: "c1" })),
      clearMagpie: vi.fn(async () => 0),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    fireEvent.click(await screen.findByRole("button", { name: "立即同步" }));
    expect(await screen.findByText("已同步 2 条请求。")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText("1,500")).toBeInTheDocument());
    expect(screen.getByText("300")).toBeInTheDocument();
  });
});
