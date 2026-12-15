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
    reasoningTokens: 0,
    costEstimate: null,
    currency: null,
    lastEventAt: null,
    latencyMsTotal: 0,
    latencyCount: 0,
    ttftMsTotal: 0,
    ttftCount: 0,
    cursor: null,
    cursorState: "uninitialized",
    lastSyncAt: null,
    aggregate: null,
    facets: { agents: [], providers: [], models: [] },
    requests: [],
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
    syncMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "ledger" as const, baseline: false, cursor: null })),
    clearMagpie: vi.fn(async () => 0),
    resetMagpieCursor: vi.fn(async () => ({ applied: 0, pages: 1, mode: "http" as const, baseline: true, cursor: "c" })),
    backfillMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "backfill" as const, baseline: false, cursor: null })),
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
    const address = screen.getByLabelText(/Magpie 回环地址/);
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

  it("renders the Magpie aggregate, request table, and applies filters", async () => {
    const bridge = makeBridge({
      getMagpieSettings: vi.fn(async () => ({
        enabled: true,
        baseUrl: "http://127.0.0.1:9910",
        ledgerDetected: true,
      })),
      magpieActivity: vi.fn(async () =>
        activity({
          requestCount: 1,
          cursorState: "ok",
          lastSyncAt: 1_700_000_000,
          aggregate: {
            period: "30d",
            since: "2026-11-16T00:00:00Z",
            calls: 10,
            errors: 1,
            retried: 0,
            canceled: 0,
            inputTokens: 100,
            outputTokens: 50,
            cacheReadTokens: 20,
            cacheWriteTokens: 0,
            reasoningTokens: 5,
            costEstimate: 1.2,
            credits: 0.5,
            ttftMs: 300,
            timed: 3,
            fetchedAt: 1_700_000_000,
          },
          facets: {
            agents: ["claude", "codex"],
            providers: ["workbuddy-ai"],
            models: ["deepseek-v4.1-flash"],
          },
          requests: [
            {
              occurredAt: "2026-12-15T15:30:26+08:00",
              agent: "claude",
              provider: "workbuddy-ai",
              model: "deepseek-v4.1-flash",
              requestedModel: "DeepSeek V4.1 Flash",
              servedModel: "deepseek-v4.1-flash",
              inputTokens: 257,
              outputTokens: 600,
              cacheReadTokens: 348544,
              cacheWriteTokens: 0,
              reasoningTokens: 207,
              costEstimate: 0.0014,
              currency: null,
              latencyMs: 7873,
              ttftMs: 6449,
              firstTextMs: null,
              status: "200",
              retryCount: 0,
              provenance: "/v1/messages",
            },
          ],
        }),
      ),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    expect(await screen.findByText("Magpie 官方聚合（/v1/magpie/usage）")).toBeInTheDocument();
    expect(screen.getAllByText("deepseek-v4.1-flash").length).toBeGreaterThan(0);
    expect(screen.getByText("7,873")).toBeInTheDocument();
    expect(screen.getAllByText("100").length).toBeGreaterThan(0);

    fireEvent.change(screen.getByLabelText("Agent"), { target: { value: "codex" } });
    await waitFor(() =>
      expect(bridge.magpieActivity).toHaveBeenLastCalledWith(30, {
        agent: "codex",
        provider: null,
        model: null,
      }),
    );
  });

  it("labels every request field with its unit and flags failed statuses", async () => {
    const bridge = makeBridge({
      getMagpieSettings: vi.fn(async () => ({
        enabled: true,
        baseUrl: "http://127.0.0.1:9910",
        ledgerDetected: true,
      })),
      magpieActivity: vi.fn(async () =>
        activity({
          requestCount: 1,
          cursorState: "ok",
          requests: [
            {
              occurredAt: "2026-12-15T17:41:59+08:00",
              agent: "claude",
              provider: "qoder-cn",
              model: "dfmodel",
              requestedModel: null,
              servedModel: null,
              inputTokens: 0,
              outputTokens: 0,
              cacheReadTokens: 0,
              cacheWriteTokens: 0,
              reasoningTokens: null,
              costEstimate: null,
              currency: null,
              latencyMs: 269_024,
              ttftMs: null,
              firstTextMs: null,
              status: "499",
              retryCount: null,
              provenance: null,
            },
          ],
        }),
      ),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    expect(await screen.findByText("时延 (ms)")).toBeInTheDocument();
    expect(screen.getAllByText("TTFT (ms)").length).toBeGreaterThan(0);
    expect(screen.getAllByText("输入 Token").length).toBeGreaterThan(0);
    expect(screen.getAllByText("推理 Token").length).toBeGreaterThan(0);
    expect(screen.getByText("缓存 Token（读/写）")).toBeInTheDocument();
    const chip = screen.getByText("499");
    expect(chip.className).toContain("request-activity__state--error");
  });

  it("offers explicit backfill and cursor reset after a feed reset", async () => {
    const bridge = makeBridge({
      getMagpieSettings: vi.fn(async () => ({
        enabled: true,
        baseUrl: "http://127.0.0.1:9910",
        ledgerDetected: true,
      })),
      syncMagpie: vi.fn(async () => {
        throw { code: "MAGPIE_FEED_RESET_REQUIRED", message: "cursor expired" };
      }),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    fireEvent.click(await screen.findByRole("button", { name: "立即同步" }));
    expect(await screen.findByText(/Magpie 拒绝了当前同步游标/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "重置游标" }));
    await waitFor(() => expect(bridge.resetMagpieCursor).toHaveBeenCalledOnce());

    fireEvent.click(screen.getByRole("button", { name: "回填最近 30 天" }));
    await waitFor(() => expect(bridge.backfillMagpie).toHaveBeenCalledWith("30d"));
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
      syncMagpie: vi.fn(async () => ({ applied: 2, pages: 1, mode: "ledger" as const, baseline: false, cursor: "c1" })),
      clearMagpie: vi.fn(async () => 0),
    resetMagpieCursor: vi.fn(async () => ({ applied: 0, pages: 1, mode: "http" as const, baseline: true, cursor: "c" })),
    backfillMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "backfill" as const, baseline: false, cursor: null })),
    });
    render(<RequestActivitySection bridge={bridge} reloadSignal={0} />);

    fireEvent.click(await screen.findByRole("button", { name: "立即同步" }));
    expect(await screen.findByText("已同步 2 条请求。")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText("1,500")).toBeInTheDocument());
    expect(screen.getByText("300")).toBeInTheDocument();
  });
});
