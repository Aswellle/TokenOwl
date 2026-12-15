import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";

const {
  mockListAccounts,
  mockRefresh,
  mockCreateAccount,
  mockDeleteAccount,
  mockUpdateAccountCredential,
  mockManifestProfiles,
  mockLanConsentBegin,
  mockGetDockCollapsed,
  mockSetDockCollapsed,
  mockListen,
} = vi.hoisted(() => ({
  mockListAccounts: vi.fn(),
  mockRefresh: vi.fn(),
  mockCreateAccount: vi.fn(),
  mockDeleteAccount: vi.fn(),
  mockUpdateAccountCredential: vi.fn(),
  mockManifestProfiles: vi.fn(),
  mockLanConsentBegin: vi.fn(),
  mockGetDockCollapsed: vi.fn(async () => false),
  mockSetDockCollapsed: vi.fn(async () => undefined),
  mockListen: vi.fn(() => new Promise(() => {})),
}));

vi.mock("@lobehub/icons", () => ({ ProviderIcon: () => null }));
vi.mock("@tauri-apps/api/event", () => ({ listen: mockListen }));
vi.mock("../lib/tauri", () => ({
  listenWithRetry: vi.fn(async () => null),
  isTauri: vi.fn(() => false),
  bridgeErrorCode: (error: unknown) =>
    typeof error === "object" && error !== null && "code" in error
      ? String((error as { code: unknown }).code)
      : null,
  bridgeErrorText: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
  shell: {
    openDashboard: vi.fn(),
    showBubble: vi.fn(),
    persistBubblePosition: vi.fn(),
    openProjectPage: vi.fn(),
    startDashboardDrag: vi.fn(),
    titlebarDoubleClick: vi.fn(),
  },
  tauriBridge: {
    listAccounts: mockListAccounts,
    createAccount: mockCreateAccount,
    accountTargetIsLan: vi.fn().mockResolvedValue(false),
    lanConsentBegin: mockLanConsentBegin,
    deleteAccount: mockDeleteAccount,
    updateAccountCredential: mockUpdateAccountCredential,
    refresh: mockRefresh,
    getRefreshSettings: vi.fn().mockResolvedValue({ adaptive: false, cadenceMinutes: 0 }),
    setRefreshSettings: vi.fn().mockResolvedValue(undefined),
    checkForUpdate: vi.fn(),
    installUpdate: vi.fn(),
    listNotifications: vi.fn().mockResolvedValue([]),
    markNotificationsRead: vi.fn(),
    getNotificationPreferences: vi.fn(),
    setNotificationPreferences: vi.fn(),
    historySummary: vi.fn(),
    historyBreakdown: vi.fn().mockResolvedValue([]),
    providerMatrix: vi.fn().mockResolvedValue([]),
    manifestProfiles: mockManifestProfiles,
    usageWindows: vi.fn(),
    getProxy: vi.fn(async () => null),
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
    setProxy: vi.fn(async () => undefined),
    getDockCollapsed: mockGetDockCollapsed,
    setDockCollapsed: mockSetDockCollapsed,
  },
}));

import { App } from "../features/dashboard/App";

const mockAccount = {
  id: "acc-1",
  providerId: "openai",
  providerName: "OpenAI",
  label: "Test Account",
  status: "healthy" as const,
  freshness: "fresh" as const,
  snapshots: [],
  source: "OFFICIAL_API",
  lastUpdatedAt: 1_762_000_000,
};

describe("titlebar window controls", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockManifestProfiles.mockResolvedValue({ profiles: [], skipped: [] });
  });

  it("drags from the non-interactive strip and asks Rust for the double-click cycle", async () => {
    const tauri = await import("../lib/tauri");
    vi.mocked(tauri.isTauri).mockReturnValue(true);
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    const spacer = document.querySelector(".titlebar__spacer") as HTMLElement;
    expect(spacer).toBeTruthy();
    fireEvent.mouseDown(spacer, { button: 0, detail: 1 });
    expect(tauri.shell.startDashboardDrag).toHaveBeenCalledOnce();

    fireEvent.doubleClick(spacer);
    expect(tauri.shell.titlebarDoubleClick).toHaveBeenCalledOnce();
  });

  it("never hijacks a control inside the titlebar", async () => {
    const tauri = await import("../lib/tauri");
    vi.mocked(tauri.isTauri).mockReturnValue(true);
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    const pill = screen.getByRole("button", { name: /^Bubble$/ });
    fireEvent.mouseDown(pill, { button: 0, detail: 1 });
    fireEvent.doubleClick(pill);
    expect(tauri.shell.startDashboardDrag).not.toHaveBeenCalled();
    expect(tauri.shell.titlebarDoubleClick).not.toHaveBeenCalled();
  });
});

describe("Dashboard state machine", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockManifestProfiles.mockResolvedValue({ profiles: [], skipped: [] });
    mockLanConsentBegin.mockResolvedValue(null);
  });

  it("transitions from loading to ready on successful load", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());
  });

  it("close light collapses to the bubble instead of plain hiding", async () => {
    const tauri = await import("../lib/tauri");
    vi.mocked(tauri.isTauri).mockReturnValue(true);
    vi.mocked(tauri.shell.showBubble).mockResolvedValue(undefined);
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "关闭面板（回到 Bubble）" }));
    expect(tauri.shell.showBubble).toHaveBeenCalled();
  });

  it("transitions to offline on load failure", async () => {
    mockListAccounts.mockRejectedValue(new Error("network error"));
    render(<App />);
    // The offline copy appears in both the status chip and the empty state;
    // one of each is exactly the point.
    await waitFor(() =>
      expect(screen.getAllByText(/本地服务不可用|offline/i).length).toBeGreaterThan(0),
    );
  });

  it("shows empty state when no accounts", async () => {
    mockListAccounts.mockResolvedValue([]);
    render(<App />);
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /添加账户|Add Provider/i })).toBeInTheDocument(),
    );
  });

  it("handles refresh success", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    mockRefresh.mockResolvedValue([{ ...mockAccount, status: "healthy" }]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /全部刷新/ }));

    await waitFor(() => expect(mockRefresh).toHaveBeenCalled());
  });

  it("handles refresh failure with an actionable first-refresh notice", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    mockRefresh.mockRejectedValue(new Error("refresh failed"));
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /全部刷新/ }));

    await waitFor(() =>
      expect(screen.getByText(/首次刷新失败/)).toBeInTheDocument(),
    );
  });

  it("filters accounts by the needs-attention chip", async () => {
    const healthyAccount = { ...mockAccount, id: "acc-1", status: "healthy" as const };
    const errorAccount = {
      ...mockAccount,
      id: "acc-2",
      status: "error" as const,
      label: "Error Account",
    };
    mockListAccounts.mockResolvedValue([healthyAccount, errorAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());
    expect(screen.getByText("Error Account")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /需处理/ }));

    await waitFor(() =>
      expect(screen.queryByText("Test Account")).not.toBeInTheDocument(),
    );
    expect(screen.getByText("Error Account")).toBeInTheDocument();
  });

  it("removes an account after the inline confirm", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    mockDeleteAccount.mockResolvedValue(undefined);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /移除账户 Test Account/ }));
    const confirm = await screen.findByRole("button", { name: /确认移除/ });
    fireEvent.click(confirm);

    await waitFor(() => expect(mockDeleteAccount).toHaveBeenCalledWith("acc-1"));
  });

  it("offers a masked key update on an erroring account and saves the typed key", async () => {
    const errorAccount = { ...mockAccount, status: "error" as const, errorCode: "AuthExpired" };
    const refreshed = { ...errorAccount, status: "healthy" as const };
    mockListAccounts.mockResolvedValue([errorAccount]);
    mockUpdateAccountCredential.mockResolvedValue({
      outcome: "validated_and_saved",
      account: refreshed,
    });
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /更新账户 Test Account 的 API 密钥/ }));
    const input = await screen.findByLabelText("新的 API 密钥");
    expect(input).toHaveAttribute("type", "password");

    fireEvent.change(input, { target: { value: "sk-new-key" } });
    fireEvent.click(screen.getByRole("button", { name: "保存并验证" }));

    await waitFor(() =>
      expect(mockUpdateAccountCredential).toHaveBeenCalledWith("acc-1", "sk-new-key"),
    );
    // The dialog closes after a successful save.
    await waitFor(() =>
      expect(screen.queryByLabelText("新的 API 密钥")).toBeNull(),
    );
  });

  it("hides the key recovery action from healthy accounts", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());
    expect(
      screen.queryByRole("button", { name: /更新账户 Test Account 的 API 密钥/ }),
    ).toBeNull();
  });

  it("directs an expired-key refresh failure to the row's key update action", async () => {
    mockListAccounts
      .mockResolvedValueOnce([mockAccount])
      // The failed refresh persisted its diagnostics; the follow-up list is
      // what carries the stable code the recovery action keys on.
      .mockResolvedValue([{ ...mockAccount, status: "error", errorCode: "AuthExpired" }]);
    mockRefresh.mockRejectedValue({
      code: "AuthExpired",
      message: "provider request failed",
    });
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /刷新账户 Test Account/ }));
    await waitFor(() => expect(screen.getByText(/密钥已失效或被拒绝/)).toBeInTheDocument());
    expect(
      await screen.findByRole("button", { name: /更新账户 Test Account 的 API 密钥/ }),
    ).toBeInTheDocument();
    // The structured error text never reaches the notice; the actionable
    // guidance does.
    expect(screen.queryByText("provider request failed")).toBeNull();
  });

  it("keeps the key dialog open when the update fails", async () => {
    const errorAccount = { ...mockAccount, status: "error" as const, errorCode: "AuthExpired" };
    mockListAccounts.mockResolvedValue([errorAccount]);
    mockUpdateAccountCredential.mockRejectedValue(new Error("store unavailable"));
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /更新账户 Test Account 的 API 密钥/ }));
    const input = await screen.findByLabelText("新的 API 密钥");
    fireEvent.change(input, { target: { value: "sk-bad-key" } });
    fireEvent.click(screen.getByRole("button", { name: "保存并验证" }));

    await waitFor(() => expect(screen.getByText(/密钥更新失败/)).toBeInTheDocument());
    expect(screen.getByLabelText("新的 API 密钥")).toBeInTheDocument();
  });

  it("returns to the overview from a provider view on Escape", async () => {
    mockListAccounts.mockResolvedValue([mockAccount]);
    render(<App />);
    await waitFor(() => expect(screen.getByText("Test Account")).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: /查看供应商/ }));
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: "Test Account" })).toBeVisible(),
    );

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.getByRole("heading", { name: "概览" })).toBeVisible());
  });

  it("shows the setup form when add provider is clicked", async () => {
    mockListAccounts.mockResolvedValue([]);
    render(<App />);
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /添加账户|Add Provider/i })).toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("button", { name: /添加账户|Add Provider/i }));

    await waitFor(() =>
      expect(screen.getByLabelText(/账户名称|Account name/i)).toBeInTheDocument(),
    );
  });

  it("badges quota-less providers in the picker and explains the empty dashboard", async () => {
    mockListAccounts.mockResolvedValue([]);
    mockManifestProfiles.mockResolvedValue({
      profiles: [
        {
          id: "openai",
          name: "OpenAI",
          baseUrl: "https://api.openai.com/v1",
          apiFormat: "openai-compatible",
          customBaseUrl: false,
          level: "L2",
          accountTypes: ["api"],
          quotaUnits: ["token"],
          targetWindows: ["provider-defined"],
          endpoints: { models: "/models" },
        },
      ],
      skipped: [],
    community: [],
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /添加账户/ }));
    await waitFor(() =>
      expect(screen.getByLabelText(/账户名称|Account name/i)).toBeInTheDocument(),
    );
    await waitFor(() => expect(screen.getByText("OpenAI")).toBeInTheDocument());

    const pickerButton = screen.getByRole("button", { name: /OpenAI/ });
    expect(pickerButton).toHaveTextContent("无额度接口");
    fireEvent.click(pickerButton);
    await waitFor(() =>
      expect(screen.getByText(/未公开密钥级额度查询接口/)).toBeInTheDocument(),
    );
  });

  describe("bottom dock collapse", () => {
    beforeEach(() => {
      mockGetDockCollapsed.mockResolvedValue(false);
      mockSetDockCollapsed.mockResolvedValue(undefined);
    });

    it("shows the dock with an expanded collapse control on load", async () => {
      mockListAccounts.mockResolvedValue([]);
      render(<App />);
      const collapse = await screen.findByRole("button", { name: "收起控制台" });
      expect(collapse).toHaveAttribute("aria-expanded", "true");
      expect(collapse).toHaveAttribute("aria-controls", "dock");
      expect(document.querySelector(".dock-wrap--collapsed")).toBeNull();
    });

    it("collapses the dock, keeps the collapsed layout when persistence fails", async () => {
      mockListAccounts.mockResolvedValue([]);
      mockSetDockCollapsed.mockRejectedValue(new Error("store busy"));
      render(<App />);
      fireEvent.click(await screen.findByRole("button", { name: "收起控制台" }));

      await waitFor(() =>
        expect(mockSetDockCollapsed).toHaveBeenCalledWith(true),
      );
      // The layout follows what the user sees even if the save failed.
      expect(document.querySelector(".dock-wrap--collapsed")).not.toBeNull();
      expect(screen.getByRole("button", { name: "显示控制台" })).toBeInTheDocument();
      // The collapsed dock is out of the tab order entirely.
      expect(document.querySelector("#dock")).toHaveAttribute("inert");
    });

    it("expands the dock again from the floating handle", async () => {
      mockListAccounts.mockResolvedValue([]);
      mockGetDockCollapsed.mockResolvedValue(true);
      render(<App />);
      const handle = await screen.findByRole("button", { name: "显示控制台" });
      expect(handle).toHaveAttribute("aria-expanded", "false");
      expect(document.querySelector(".dock-wrap--collapsed")).not.toBeNull();

      fireEvent.click(handle);
      await waitFor(() =>
        expect(mockSetDockCollapsed).toHaveBeenCalledWith(false),
      );
      await waitFor(() =>
        expect(document.querySelector(".dock-wrap--collapsed")).toBeNull(),
      );
      // The handle leaves through an exit animation, so its removal is not
      // synchronous with the click.
      await waitFor(() =>
        expect(screen.queryByRole("button", { name: "显示控制台" })).toBeNull(),
      );
    });

    it("re-applies the persisted collapsed dock on load", async () => {
      mockListAccounts.mockResolvedValue([]);
      mockGetDockCollapsed.mockResolvedValue(true);
      render(<App />);
      await waitFor(() =>
        expect(document.querySelector(".dock-wrap--collapsed")).not.toBeNull(),
      );
      expect(screen.getByRole("button", { name: "显示控制台" })).toBeInTheDocument();
      expect(mockSetDockCollapsed).not.toHaveBeenCalled();
    });
  });
});
