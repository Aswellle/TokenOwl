import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { NotificationSection } from "../features/dashboard/components/NotificationSection";
import type {
  AccountViewModel,
  DashboardBridge,
  GenericOpenAiAccountInput,
  NotificationPreferencesViewModel,
  NotificationViewModel,
} from "../types";

const prefs: NotificationPreferencesViewModel = {
  enabled: true,
  silentMode: false,
  criticalOnly: false,
  lowQuotaThreshold: 20,
  balanceThreshold: null,
  resetSoonWindow: 1_800,
  projectedExhaustionHorizon: 2_700,
  quietHoursStart: 1320,
  quietHoursEnd: 480,
};

const items: NotificationViewModel[] = [
  {
    id: "n1",
    kind: "low_quota",
    severity: "CRITICAL",
    title: "额度紧张",
    message: "「测试账户」的额度仅剩 5%。",
    accountId: "a1",
    providerId: "p1",
    createdAt: Date.now() - 60_000,
    readAt: null,
  },
  {
    id: "n2",
    kind: "reset_approaching",
    severity: "INFO",
    title: "额度即将重置",
    message: "「测试账户」的额度将在约 30 分钟后重置。",
    accountId: "a1",
    providerId: "p1",
    createdAt: Date.now() - 120_000,
    readAt: Date.now() - 30_000,
  },
];

function makeBridge(overrides: Partial<DashboardBridge> = {}): DashboardBridge {
  return {
    listAccounts: vi.fn(async () => []),
    accountTargetIsLan: vi.fn(async () => false),
    lanConsentBegin: vi.fn().mockResolvedValue(null),
    createAccount: vi.fn(
      async (input: GenericOpenAiAccountInput): Promise<AccountViewModel> => ({
        id: "created",
        providerId: input.providerId,
        providerName: "测试供应商",
        label: input.label,
        status: "healthy",
        freshness: "unknown",
        snapshots: [],
      }),
    ),
    deleteAccount: vi.fn(async () => {}),
    updateAccountCredential: vi.fn(async () => {
      throw new Error("not used");
    }),
    localUsageSources: vi.fn(async () => ({
      sources: [],
      enabled: [],
    })),
    setLocalUsageSource: vi.fn(async () => {}),
    scanLocalUsage: vi.fn(async () => []),
    localUsageSummary: vi.fn(async () => ({
      days: [],
      totals: {
        dayStartUnix: 0,
        model: "total",
        inputTokens: 0,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        eventCount: 0,
      },
      sourceCounts: [],
    })),
    clearLocalUsage: vi.fn(async () => 0),
    exportHistory: vi.fn(async () => ({ path: "C:\mock\export.csv", rows: 0 })),
    exportAccountConfig: vi.fn(async () => ({ path: "C:\mockccounts.json", accounts: 0 })),
    previewAccountImport: vi.fn(async () => ({ schemaVersion: 1, exportedAt: 0, entries: [] })),
    pickImportFile: vi.fn(async () => null),
    testAccountEndpoints: vi.fn(async (accountId: string) => ({
      accountId,
      providerId: "test",
      customEndpoint: false,
      testedAt: 0,
      probes: [],
    })),
    diagnosticsPreview: vi.fn(async () => ({ token: "0", generatedAt: 0, json: "{}" })),
    exportDiagnostics: vi.fn(async () => ({ path: "/tmp/diagnostics.json", bytes: 2 })),
    refresh: vi.fn(async () => []),
    getRefreshSettings: vi.fn(async () => ({ adaptive: false, cadenceMinutes: 0 })),
    setRefreshSettings: vi.fn(async () => {}),
    checkForUpdate: vi.fn(async () => null),
    installUpdate: vi.fn(async () => {}),
    listNotifications: vi.fn(async () => structuredClone(items)),
    markNotificationsRead: vi.fn(async () => {}),
    getNotificationPreferences: vi.fn(async () => structuredClone(prefs)),
    setNotificationPreferences: vi.fn(async () => {}),
    historySummary: vi.fn(async () => ({
      days: [],
      totalTokens: 0,
      totalCost: null,
      currency: null,
      activeDays: 0,
      rangeDays: 182,
    })),
    historyBreakdown: vi.fn(async () => []),
    providerMatrix: vi.fn(async () => []),
    manifestProfiles: vi.fn(async () => ({ profiles: [], skipped: [], community: [] })),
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
    getProxyRouting: async () => ({ domestic: "direct", international: "system" } as const),
    setProxyRouting: async (routing) => routing,
    getSystemProxy: async () => ({
      resolved: false,
      active: false,
      source: null,
      httpEndpoint: null,
      httpsEndpoint: null,
      bypassRules: 0,
      note: null,
    }),
    setProxy: vi.fn(async () => undefined),
    getDockCollapsed: vi.fn(async () => false),
    setDockCollapsed: vi.fn(async () => undefined),
    usageWindows: vi.fn(async () => ({
      hours2: { tokens: 0, cost: null, currency: null, hasData: false },
      hours24: { tokens: 0, cost: null, currency: null, hasData: false },
      days30: { tokens: 0, cost: null, currency: null, hasData: false },
    })),
    ...overrides,
  };
}

describe("NotificationSection", () => {
  it("renders notification titles, messages, and severity labels", async () => {
    render(<NotificationSection bridge={makeBridge()} reloadSignal={0} />);
    expect(await screen.findByText("额度紧张", { selector: ".notif__title" })).toBeInTheDocument();
    expect(screen.getByText(/仅剩 5%/)).toBeInTheDocument();
    expect(screen.getByText("紧急")).toBeInTheDocument();
    expect(screen.getByText("信息")).toBeInTheDocument();
  });

  it("shows the unread count and marks all notifications read", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("1 条未读")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "标记所有通知为已读" }));
    await waitFor(() =>
      expect(bridge.markNotificationsRead).toHaveBeenCalledWith(),
    );
  });

  it("marks a single notification read by id", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    const buttons = await screen.findAllByRole("button", { name: /标记通知已读/ });
    fireEvent.click(buttons[0]);
    await waitFor(() =>
      expect(bridge.markNotificationsRead).toHaveBeenCalledWith(["n1"]),
    );
  });

  it("renders the empty state when there are no notifications", async () => {
    const bridge = makeBridge({ listNotifications: vi.fn(async () => []) });
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("一切正常，暂无需要处理的事项。额度告警、预测耗尽与恢复通知会出现在这里。")).toBeInTheDocument();
  });

  it("persists preference toggles immediately", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });
    fireEvent.click(screen.getByLabelText(/^启用通知/));
    await waitFor(() =>
      expect(bridge.setNotificationPreferences).toHaveBeenCalledWith(
        expect.objectContaining({ enabled: false }),
      ),
    );
  });

  it("does not toggle a checkbox when its row text is clicked", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("通知设置", { selector: ".notif-settings__title" });
    const toggle = screen.getByRole("checkbox", { name: /^启用通知/ });
    expect(toggle).toBeChecked();

    fireEvent.click(screen.getByText("启用通知", { selector: ".setting-row__label" }));

    await waitFor(() => expect(toggle).toBeChecked());
    expect(bridge.setNotificationPreferences).not.toHaveBeenCalled();
  });

  it("commits number preferences on blur", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });
    const threshold = screen.getByLabelText(/低额度阈值/);
    fireEvent.change(threshold, { target: { value: "15" } });
    // Let React commit the controlled value before blur reads it; under a
    // loaded worker the blur handler could otherwise observe the old "20".
    await waitFor(() => expect(threshold).toHaveValue(15));
    fireEvent.blur(threshold);
    await waitFor(() =>
      expect(bridge.setNotificationPreferences).toHaveBeenCalledWith(
        expect.objectContaining({ lowQuotaThreshold: 15 }),
      ),
    );
  });

  it("does not save when a field is focused and left unchanged", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });

    for (const label of [/低额度阈值/, /余额下限/, /重置提前提醒/, /耗尽预测提前量/]) {
      const field = screen.getByLabelText(label);
      fireEvent.focus(field);
      fireEvent.blur(field);
    }

    // No edit happened, so no write and no "已保存" flash may appear.
    expect(bridge.setNotificationPreferences).not.toHaveBeenCalled();
    expect(screen.queryByText("已保存")).not.toBeInTheDocument();
  });

  it("treats clearing an already-empty optional field as no change", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });

    const balance = screen.getByLabelText(/余额下限/);
    expect(balance).toHaveValue(null);
    fireEvent.focus(balance);
    fireEvent.blur(balance);

    expect(bridge.setNotificationPreferences).not.toHaveBeenCalled();
  });

  it("names an out-of-range value instead of writing it", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });

    const threshold = screen.getByLabelText(/低额度阈值/);
    fireEvent.change(threshold, { target: { value: "150" } });
    await waitFor(() => expect(threshold).toHaveValue(150));
    fireEvent.blur(threshold);

    expect(await screen.findByText(/请输入 1–99/)).toBeInTheDocument();
    expect(bridge.setNotificationPreferences).not.toHaveBeenCalled();
  });

  it("explains unreadable preferences while keeping the log usable", async () => {
    const bridge = makeBridge({
      getNotificationPreferences: vi.fn(async () => {
        throw new Error("offline");
      }),
    });
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("额度紧张", { selector: ".notif__title" })).toBeInTheDocument();
    // The failure is named instead of silently hiding the settings section.
    expect(screen.getByText(/通知设置暂时无法读取/)).toBeInTheDocument();
    expect(document.querySelector(".notif-settings")).toBeNull();
  });

  it("shows an error and rolls back when saving preferences fails", async () => {
    const bridge = makeBridge({
      setNotificationPreferences: vi.fn(async () => {
        throw new Error("rejected");
      }),
    });
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("额度紧张", { selector: ".notif__title" });
    const toggle = screen.getByLabelText(/^启用通知/);
    fireEvent.click(toggle);
    expect(await screen.findByRole("alert")).toHaveTextContent("保存失败");
    // The checkbox shows the persisted value again, not the rejected edit.
    expect(toggle).toBeChecked();
  });

  it("reports a failed log read instead of showing a false empty inbox", async () => {
    const bridge = makeBridge({
      listNotifications: vi.fn(async () => {
        throw new Error("offline");
      }),
    });
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    expect(await screen.findByText("通知暂时无法读取，请稍后重试。")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "重试" })).toBeInTheDocument();
    expect(
      screen.queryByText("一切正常，暂无需要处理的事项。额度告警、预测耗尽与恢复通知会出现在这里。"),
    ).toBeNull();
  });

  it("surfaces a failed mark-read instead of silently keeping the badge", async () => {
    const bridge = makeBridge({
      markNotificationsRead: vi.fn(async () => {
        throw new Error("rejected");
      }),
    });
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    fireEvent.click(
      await screen.findByRole("button", { name: "标记通知已读：额度紧张" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("标记已读失败");
    expect(screen.getByText("1 条未读")).toBeInTheDocument();
  });
});

describe("notification settings disclosure", () => {
  it("summarizes the live state on the collapsed header", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    // The fixture runs with alerting on and quiet hours 22:00–08:00: the
    // collapsed row answers both questions without opening the panel.
    await screen.findByText("通知设置", { selector: ".notif-settings__title" });
    expect(
      document.querySelector(".notif-settings__state"),
    ).toHaveTextContent("已启用 · 安静时段 22:00–08:00");
  });

  it("flips the summary to disabled and mutes every control when alerting is off", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    fireEvent.click(await screen.findByRole("checkbox", { name: /启用通知/ }));
    await waitFor(() =>
      expect(bridge.setNotificationPreferences).toHaveBeenCalledWith(
        expect.objectContaining({ enabled: false }),
      ),
    );
    expect(screen.getByText("已停用")).toBeInTheDocument();
    // The nested groups inherit the fieldset's disable, so one flag mutes all.
    expect(screen.getByLabelText(/低额度阈值/)).toBeDisabled();
    expect(screen.getByLabelText(/静默模式/)).toBeDisabled();
  });

  it("groups the controls under named headings", async () => {
    const bridge = makeBridge();
    render(<NotificationSection bridge={bridge} reloadSignal={0} />);
    await screen.findByText("通知设置", { selector: ".notif-settings__title" });
    for (const group of ["系统通知", "提醒条件", "提醒时机", "安静时段"]) {
      expect(
        screen.getByRole("heading", { name: group, level: 3 }),
      ).toBeInTheDocument();
    }
    // The 5–1440 minute constraint is visible, not just an input attribute.
    expect(screen.getByText(/5–1440 分钟/)).toBeInTheDocument();
  });

  it("templates the critical-only example with the live threshold", async () => {
    const bridge = makeBridge();
    render(
      <NotificationSection
        bridge={{ ...bridge, getNotificationPreferences: vi.fn(async () => ({ ...prefs, lowQuotaThreshold: 25 })) }}
        reloadSignal={0}
      />,
    );
    // The example quotes the configured 25% instead of a frozen number.
    expect(await screen.findByText(/额度低于 25%/)).toBeInTheDocument();
    expect(screen.queryByText(/额度低于 10%/)).not.toBeInTheDocument();
  });
});
