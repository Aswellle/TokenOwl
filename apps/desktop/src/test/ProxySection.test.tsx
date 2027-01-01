import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { ProxySection } from "../features/dashboard/components/ProxySection";
import type { DashboardBridge } from "../types";

function makeBridge(overrides: Partial<DashboardBridge> = {}): DashboardBridge {
  return {
    getProxy: vi.fn(async () => null),
    setProxy: vi.fn(async () => undefined),
    getProxyRouting: vi.fn(async () => ({ domestic: "direct", international: "system" })),
    setProxyRouting: vi.fn(async (routing) => routing),
    getSystemProxy: vi.fn(async () => ({
      resolved: false,
      active: false,
      source: null,
      httpEndpoint: null,
      httpsEndpoint: null,
      bypassRules: 0,
      note: null,
    })),
    lanTrustList: vi.fn(async () => []),
    lanTrustAdd: vi.fn(async () => undefined),
    lanTrustRemove: vi.fn(async () => undefined),
    previewAgentImport: vi.fn(async () => ({ generatedAt: 0, expiresAt: 0, sources: [], candidates: [] })),
    agentImportLanConsent: vi.fn(async () => null),
    commitAgentImport: vi.fn(async () => []),
    getMagpieSettings: vi.fn(async () => ({ enabled: false, baseUrl: null, ledgerDetected: false })),
    setMagpieSettings: vi.fn(async (enabled: boolean, baseUrl: string | null) => ({ enabled, baseUrl, ledgerDetected: false })),
    syncMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "ledger" as const, baseline: false, cursor: null })),
    clearMagpie: vi.fn(async () => 0),
    resetMagpieCursor: vi.fn(async () => ({ applied: 0, pages: 1, mode: "http" as const, baseline: true, cursor: "c" })),
    backfillMagpie: vi.fn(async () => ({ applied: 0, pages: 0, mode: "backfill" as const, baseline: false, cursor: null })),
    magpieActivity: vi.fn(async () => ({ from: 0, to: 0, requestCount: 0, inputTokens: 0, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0, costEstimate: null, currency: null, lastEventAt: null, latencyMsTotal: 0, latencyCount: 0, ttftMsTotal: 0, ttftCount: 0, cursor: null, cursorState: "uninitialized" as const, lastSyncAt: null, aggregate: null, facets: { agents: [], providers: [], models: [] }, requests: [], days: [] })),
    getDockCollapsed: vi.fn(async () => false),
    setDockCollapsed: vi.fn(async () => undefined),
    ...overrides,
  } as unknown as DashboardBridge;
}

describe("ProxySection", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("pre-fills the stored proxy URL and saves a trimmed value", async () => {
    const bridge = makeBridge({ getProxy: vi.fn(async () => "http://127.0.0.1:7890") });
    render(<ProxySection bridge={bridge} />);
    const input = await screen.findByRole("textbox", { name: "代理地址" });
    expect(input).toHaveValue("http://127.0.0.1:7890");

    fireEvent.change(input, { target: { value: "  http://10.0.0.8:3128  " } });
    fireEvent.click(screen.getByRole("button", { name: "保存代理地址" }));

    await waitFor(() =>
      expect(bridge.setProxy).toHaveBeenCalledWith("http://10.0.0.8:3128"),
    );
    // Saving applies immediately now; the copy must not promise a restart.
    // The group intro also says "立即生效", so match the status sentence.
    await waitFor(() =>
      expect(screen.getByText("已保存，立即生效。")).toBeInTheDocument(),
    );
  });

  it("sends null to clear when the field is empty", async () => {
    const bridge = makeBridge({ getProxy: vi.fn(async () => "http://127.0.0.1:7890") });
    render(<ProxySection bridge={bridge} />);
    const input = await screen.findByRole("textbox", { name: "代理地址" });
    fireEvent.change(input, { target: { value: "   " } });
    fireEvent.click(screen.getByRole("button", { name: "保存代理地址" }));

    await waitFor(() => expect(bridge.setProxy).toHaveBeenCalledWith(null));
    await waitFor(() => expect(screen.getByText(/已清除代理地址/)).toBeInTheDocument());
  });

  it("keeps the field editable and names the fix when the backend rejects the URL", async () => {
    const bridge = makeBridge({
      setProxy: vi.fn(async () => {
        throw {
          code: "InvalidInput",
          message: "invalid account input: proxy URL is not a valid absolute URL",
        };
      }),
    });
    render(<ProxySection bridge={bridge} />);
    const input = await screen.findByRole("textbox", { name: "代理地址" });
    fireEvent.change(input, { target: { value: "http://127.0.0.1:7890" } });
    fireEvent.click(screen.getByRole("button", { name: "保存代理地址" }));

    await waitFor(() => expect(screen.getByText(/代理地址无效/)).toBeInTheDocument());
    expect(input).toBeEnabled();
  });

  it("blames the credential store, not the URL, when the store rejects the save", async () => {
    const bridge = makeBridge({
      setProxy: vi.fn(async () => {
        throw { code: "Credential", message: "credential error: unavailable" };
      }),
    });
    render(<ProxySection bridge={bridge} />);
    const input = await screen.findByRole("textbox", { name: "代理地址" });
    fireEvent.change(input, { target: { value: "http://127.0.0.1:7890" } });
    fireEvent.click(screen.getByRole("button", { name: "保存代理地址" }));

    await waitFor(() => expect(screen.getByText(/凭据库/)).toBeInTheDocument());
    expect(input).toBeEnabled();
  });

  it("loads the routed policy and saves a changed class immediately", async () => {
    const setProxyRouting = vi.fn(async (routing) => routing);
    const bridge = makeBridge({
      getProxy: vi.fn(async () => "http://127.0.0.1:7890"),
      setProxyRouting,
    });
    render(<ProxySection bridge={bridge} />);

    const domestic = await screen.findByRole("combobox", { name: "国内供应商" });
    const international = screen.getByRole("combobox", { name: "国际供应商" });
    await waitFor(() => expect(domestic).toHaveValue("direct"));
    expect(international).toHaveValue("system");

    fireEvent.change(international, { target: { value: "direct" } });

    await waitFor(() =>
      expect(setProxyRouting).toHaveBeenCalledWith({
        domestic: "direct",
        international: "direct",
      }),
    );
  });

  it("rolls the routing select back when the save fails", async () => {
    const bridge = makeBridge({
      getProxy: vi.fn(async () => "http://127.0.0.1:7890"),
      setProxyRouting: vi.fn(async () => {
        throw new Error("rejected");
      }),
    });
    render(<ProxySection bridge={bridge} />);

    const international = await screen.findByRole("combobox", { name: "国际供应商" });
    await waitFor(() => expect(international).toHaveValue("system"));
    fireEvent.change(international, { target: { value: "direct" } });

    expect(await screen.findByText(/分流规则保存失败/)).toBeInTheDocument();
    expect(international).toHaveValue("system");
  });

  const resolved = {
    resolved: true,
    active: true,
    source: "auto_config" as const,
    httpEndpoint: "http://127.0.0.1:7897",
    httpsEndpoint: "http://127.0.0.1:7897",
    bypassRules: 3,
    note: null,
  };

  it("shows what the system route uses, as the backend resolved it", async () => {
    const bridge = makeBridge({ getSystemProxy: vi.fn(async () => resolved) });
    render(<ProxySection bridge={bridge} />);

    const line = await screen.findByText(/系统代理由自动配置脚本/);
    expect(line).toHaveTextContent("经 http://127.0.0.1:7897 转发");
    expect(line).toHaveTextContent("另有 3 条直连例外");
    // The save feedback below is the panel's only status role; the system
    // line reports changes politely instead of claiming that role too.
    expect(line).not.toHaveAttribute("role", "status");
    expect(line).toHaveAttribute("aria-live", "polite");
  });

  it("names why the system route is direct", async () => {
    const bridge = makeBridge({
      getSystemProxy: vi.fn(async () => ({
        ...resolved,
        active: false,
        source: null,
        httpEndpoint: null,
        httpsEndpoint: null,
        bypassRules: 0,
        note: "script_unresolved" as const,
      })),
    });
    render(<ProxySection bridge={bridge} />);
    expect(await screen.findByText(/无法判定/)).toBeInTheDocument();

    const inactive = makeBridge({
      getSystemProxy: vi.fn(async () => ({
        ...resolved,
        active: false,
        source: null,
        httpEndpoint: null,
        httpsEndpoint: null,
        bypassRules: 0,
        note: null,
      })),
    });
    render(<ProxySection bridge={inactive} />);
    expect(await screen.findByText(/系统当前未启用代理/)).toBeInTheDocument();
  });

  it("stays silent where the backend leaves the system proxy to the HTTP library", async () => {
    const bridge = makeBridge();
    render(<ProxySection bridge={bridge} />);
    const line = await screen.findByText(/正在读取系统代理设置/);
    expect(line).toHaveClass("proxy__system");
    expect(screen.queryByText(/系统当前未启用代理/)).not.toBeInTheDocument();
  });
});
