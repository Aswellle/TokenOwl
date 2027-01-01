import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";

// The panel no longer drives scans on a timer: a Rust background loop scans
// the enabled sources and announces new records. Capture the handler the
// panel registers so a test can deliver that announcement itself.
const registered = new Map<string, () => void>();
vi.mock("../lib/tauri", () => ({
  listenWithRetry: vi.fn(async (event: string, handler: () => void) => {
    registered.set(event, handler);
    return () => {
      registered.delete(event);
    };
  }),
}));

import { listenWithRetry } from "../lib/tauri";
import { LocalUsageSection } from "../features/dashboard/components/LocalUsageSection";
import type { DashboardBridge, LocalUsageDayView, LocalUsageSummary } from "../types";

const day = (inputTokens: number): LocalUsageDayView => ({
  dayStartUnix: 0,
  model: "total",
  inputTokens,
  outputTokens: 10,
  cacheReadTokens: 0,
  cacheWriteTokens: 0,
  eventCount: 1,
});

const summary = (inputTokens: number): LocalUsageSummary => ({
  days: [],
  totals: day(inputTokens),
  sourceCounts: [["claude-code", 1]],
});

const sources = {
  sources: [
    {
      id: "claude-code",
      name: "Claude Code",
      directories: ["~/.claude/projects"],
      fileTypes: ["*.jsonl"],
      collected: ["时间戳"],
      neverCollected: ["提示词正文"],
      verified: true,
    },
  ],
  enabled: ["claude-code"],
};

function makeBridge() {
  const bridge = {
    localUsageSources: vi.fn(async () => sources),
    localUsageSummary: vi.fn(async () => summary(1_234)),
    scanLocalUsage: vi.fn(async () => []),
    setLocalUsageSource: vi.fn(async () => undefined),
    clearLocalUsage: vi.fn(async () => 0),
  };
  return bridge as unknown as DashboardBridge & typeof bridge;
}

const originalVisibility = Object.getOwnPropertyDescriptor(document, "visibilityState");
afterEach(() => {
  if (originalVisibility) {
    Object.defineProperty(document, "visibilityState", originalVisibility);
  } else {
    // jsdom leaves the property on the prototype; delete the test override.
    Reflect.deleteProperty(document, "visibilityState");
  }
});

describe("LocalUsageSection", () => {
  beforeEach(() => {
    registered.clear();
  });

  it("does not drive scans itself and re-reads its summary on the update event", async () => {
    const bridge = makeBridge();
    render(<LocalUsageSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("1,234")).toBeTruthy();
    await waitFor(() => expect(listenWithRetry).toHaveBeenCalledWith("local-usage:updated", expect.any(Function)));
    expect(bridge.scanLocalUsage).not.toHaveBeenCalled();

    const announce = registered.get("local-usage:updated");
    expect(announce).toBeDefined();
    bridge.localUsageSummary.mockResolvedValueOnce(summary(42_000));
    announce?.();

    // 42,000 renders compactly (万), not as a grouped integer.
    expect(await screen.findByText("4.2 万")).toBeTruthy();
    expect(bridge.localUsageSummary).toHaveBeenCalledTimes(2);
    expect(bridge.scanLocalUsage).not.toHaveBeenCalled();
  });

  it("re-reads the summary when the window becomes visible again", async () => {
    const bridge = makeBridge();
    render(<LocalUsageSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("1,234")).toBeTruthy();
    const calls = bridge.localUsageSummary.mock.calls.length;

    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "hidden",
    });
    fireEvent(document, new Event("visibilitychange"));
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
    fireEvent(document, new Event("visibilitychange"));

    await waitFor(() =>
      expect(bridge.localUsageSummary.mock.calls.length).toBe(calls + 1),
    );
  });

  it("keeps the manual scan button and shows what it stored", async () => {
    const bridge = makeBridge();
    render(<LocalUsageSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("1,234")).toBeTruthy();
    bridge.localUsageSummary.mockResolvedValue(summary(9_000));

    fireEvent.click(screen.getByRole("button", { name: "立即扫描" }));

    await waitFor(() => expect(bridge.scanLocalUsage).toHaveBeenCalledTimes(1));
    expect(await screen.findByText("9,000")).toBeTruthy();
  });

  it("stops listening when it unmounts", async () => {
    const bridge = makeBridge();
    const view = render(<LocalUsageSection bridge={bridge} reloadSignal={0} />);
    await waitFor(() => expect(registered.has("local-usage:updated")).toBe(true));

    view.unmount();

    await waitFor(() => expect(registered.has("local-usage:updated")).toBe(false));
  });
});
