import type {
  AccountImportPreview,
  AccountViewModel,
  AgentImportSelectionInput,
  MagpieActivity,
  DiagnosticsExportResult,
  EndpointTestView,
  DashboardBridge,
  GenericOpenAiAccountInput,
  HistoryDayViewModel,
  HistorySummaryViewModel,
  NotificationPreferencesViewModel,
  ManifestProfileViewModel,
  NotificationViewModel,
  PickedImportFile,
  ProviderMatrixRowViewModel,
  SystemProxyView,
  RefreshSettings,
  UsageWindowsViewModel,
} from "../types";
import {
  hasScenario,
  scenarioAccounts,
  scenarioHistory,
  scenarioLatencyMs,
  scenarioNotifications,
} from "./mockScenarios";

/**
 * Demo data for `vite dev` in a plain browser, where the Tauri commands do not
 * exist. Never imported in production builds (guarded by import.meta.env.DEV at
 * the call site) and never wired to the packaged app.
 */

const minute = 60_000;
const hour = 3_600_000;

// `?empty=1` renders the first-run experience: zero accounts, no history,
// no notifications — so the empty states stay reviewable in a plain browser.
// `?scenario=` fixtures (mockScenarios.ts) cover the degraded states.
const emptyPreview =
  new URLSearchParams(window.location.search).has("empty") || hasScenario("empty");

function demoAccounts(now: number): AccountViewModel[] {
  if (emptyPreview) return [];
  const accounts: AccountViewModel[] = [
    {
      id: "demo-primary",
      providerId: "openai:demo-primary",
      providerName: "OpenAI 兼容",
      label: "OpenAI 官方",
      capabilityLevel: "L2",
      status: "healthy",
      freshness: "fresh",
      source: "OFFICIAL_API",
      lastUpdatedAt: now - 4 * minute,
      snapshots: [
        {
          id: "demo-primary-5h",
          metricName: "5 小时用量窗口",
          unit: "request",
          used: 128,
          limit: 800,
          remaining: 672,
          window: { type: "rolling", resetAt: now + 2 * hour + 24 * minute },
          observedAt: now - 4 * minute,
          source: "OFFICIAL_API",
          freshness: "fresh",
          status: "available",
        },
        {
          id: "demo-primary-week",
          metricName: "每周额度",
          unit: "currency",
          currency: "$",
          used: 12.4,
          limit: 120,
          remaining: 107.6,
          window: { type: "fixed", resetAt: now + 3 * 24 * hour },
          observedAt: now - 4 * minute,
          source: "OFFICIAL_API",
          freshness: "fresh",
          status: "available",
        },
      ],
    },
    {
      id: "demo-relay",
      providerId: "anthropic:demo-relay",
      providerName: "Anthropic",
      label: "公司中转站",
      capabilityLevel: "L2",
      status: "attention",
      freshness: "fresh",
      source: "CUSTOM_ENDPOINT",
      lastUpdatedAt: now - 11 * minute,
      snapshots: [
        {
          id: "demo-relay-day",
          metricName: "每日 Token",
          unit: "token",
          used: 1_820_000,
          limit: 2_500_000,
          remaining: 680_000,
          window: { type: "calendar", resetAt: now + 41 * minute },
          observedAt: now - 11 * minute,
          source: "CUSTOM_ENDPOINT",
          freshness: "fresh",
          status: "available",
        },
      ],
    },
    {
      id: "demo-multi",
      providerId: "deepseek:demo-multi",
      providerName: "DeepSeek",
      label: "多端点网关",
      capabilityLevel: "L3",
      status: "healthy",
      freshness: "fresh",
      source: "CUSTOM_ENDPOINT",
      lastUpdatedAt: now - 2 * minute,
      snapshots: [
        {
          id: "demo-multi-quota",
          metricName: "quota",
          unit: "token",
          used: 90,
          limit: 4_000,
          remaining: 3_910,
          window: { type: "subscription", resetAt: now + 5 * 24 * hour },
          observedAt: now - 2 * minute,
          source: "CUSTOM_ENDPOINT",
          freshness: "fresh",
          status: "available",
        },
        {
          id: "demo-multi-usage",
          metricName: "usage",
          unit: "request",
          used: 3_216,
          observedAt: now - 2 * minute,
          source: "CUSTOM_ENDPOINT",
          freshness: "fresh",
          status: "partial",
        },
        {
          id: "demo-multi-balance",
          metricName: "balance",
          unit: "currency",
          currency: "¥",
          remaining: 86.4,
          observedAt: now - 2 * minute,
          source: "CUSTOM_ENDPOINT",
          freshness: "fresh",
          status: "partial",
        },
        {
          id: "demo-multi-reset",
          metricName: "quota",
          unit: "unknown",
          observedAt: now - 2 * minute,
          source: "CUSTOM_ENDPOINT",
          freshness: "fresh",
          status: "error",
        },
      ],
    },
    {
      id: "demo-backup",
      providerId: "gemini:demo-backup",
      providerName: "Google Gemini",
      label: "备用网关",
      capabilityLevel: "L2",
      status: "error",
      freshness: "expired",
      errorCode: "HTTP 502",
      errorMessage: "上游返回 502，已保留最近一次成功的数据。",
      source: "OFFICIAL_API",
      lastUpdatedAt: now - 9 * hour,
      snapshots: [
        {
          id: "demo-backup-5h",
          metricName: "5 小时用量窗口",
          unit: "request",
          used: 310,
          limit: 600,
          remaining: 290,
          window: { type: "rolling", resetAt: now + 55 * minute },
          observedAt: now - 9 * hour,
          source: "CACHED",
          freshness: "expired",
          status: "available",
        },
      ],
    },
  ];
  // The preview has no background loop; give every account the schedule the
  // real diagnostics DTO would carry so the row footer stays reviewable.
  const scheduled = accounts.map((account) => {
    const status: "failed" | "healthy" =
      account.status === "error" ? "failed" : "healthy";
    return {
      ...account,
      diagnostics: {
        status,
        consecutiveFailures: 0,
        nextScheduledAt: Math.floor(now / 1000) + 300,
        ...account.diagnostics,
      },
    };
  });
  return scenarioAccounts(scheduled, now);
}

function demoNotifications(now: number): NotificationViewModel[] {
  if (emptyPreview) return [];
  return scenarioNotifications([
    {
      id: "demo-ntf-1",
      kind: "low_quota",
      severity: "CRITICAL",
      title: "额度紧张",
      message: "「公司中转站」的每日 Token 仅剩 5%。",
      accountId: "demo-relay",
      providerId: "anthropic:demo-relay",
      createdAt: now - 6 * minute,
      readAt: null,
    },
    {
      id: "demo-ntf-2",
      kind: "reset_approaching",
      severity: "INFO",
      title: "额度即将重置",
      message: "「公司中转站」的额度将在约 45 分钟后重置。",
      accountId: "demo-relay",
      providerId: "anthropic:demo-relay",
      createdAt: now - 40 * minute,
      readAt: null,
    },
    {
      id: "demo-ntf-3",
      kind: "provider_unreachable",
      severity: "WARNING",
      title: "长时间无法连接",
      message: "「备用网关」已连续 3 次刷新失败，请检查网络或服务状态。",
      accountId: "demo-backup",
      providerId: "gemini:demo-backup",
      createdAt: now - 3 * hour,
      readAt: now - 2 * hour,
    },
  ]);
}

const demoPreferences: NotificationPreferencesViewModel = {
  enabled: true,
  silentMode: false,
  criticalOnly: false,
  lowQuotaThreshold: 20,
  balanceThreshold: null,
  resetSoonWindow: 1_800,  projectedExhaustionHorizon: 2700,
  quietHoursStart: 1320,
  quietHoursEnd: 480,

};

/** Deterministic PRNG so the demo heatmap is stable within a session. */
function mulberry32(seed: number): () => number {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function demoHistory(now: number): HistorySummaryViewModel {
  if (emptyPreview) {
    return {
      days: [],
      totalTokens: 0,
      totalCost: null,
      currency: null,
      activeDays: 0,
      rangeDays: 182,
    };
  }
  const rand = mulberry32(20261011);
  const rangeDays = 182;
  const recordingDays = 120;
  const today = new Date(new Date(now).toDateString());
  const days: HistoryDayViewModel[] = [];
  let totalTokens = 0;
  let totalCost = 0;
  let activeDays = 0;
  for (let offset = rangeDays - 1; offset >= 0; offset--) {
    const date = new Date(today.getTime() - offset * 86_400_000);
    const dayStart = Math.floor(date.getTime() / 1000);
    const hasData = offset < recordingDays;
    const weekday = date.getDay();
    const weekendFactor = weekday === 0 || weekday === 6 ? 0.35 : 1;
    // Adoption ramp: usage grows as the app keeps recording.
    const ramp = offset > recordingDays - 30 ? 1 : offset > recordingDays - 75 ? 0.55 : 0.2;
    const active = hasData && rand() > 0.14 ? 1 : 0;
    const tokens = active
      ? Math.round((150_000 + rand() * 1_600_000) * weekendFactor * ramp)
      : 0;
    const cost = active ? Math.round((tokens / 1_000_000) * 4.5 * (0.8 + rand() * 0.4) * 100) / 100 : 0;
    if (tokens > 0) activeDays += 1;
    totalTokens += tokens;
    totalCost += cost;
    days.push({
      dayStart,
      tokens,
      cost: cost > 0 ? cost : null,
      currency: cost > 0 ? "¥" : null,
      hasData,
    });
  }
  return scenarioHistory({
    days,
    totalTokens,
    totalCost: totalCost > 0 ? Math.round(totalCost * 100) / 100 : null,
    currency: totalCost > 0 ? "¥" : null,
    activeDays,
    rangeDays,
  });
}

export function createMockBridge(): DashboardBridge {
  let accounts = demoAccounts(Date.now());
  // Local usage sources the preview has opted into; starts off, like the
  // real setting's safe default.
  let mockLocalUsageEnabled: string[] = [];
  let mockLocalUsageCleared = false;
  let notifications = demoNotifications(Date.now());
  let preferences: NotificationPreferencesViewModel = { ...demoPreferences };
  let refreshSettings: RefreshSettings = { adaptive: false, cadenceMinutes: 0 };
  const latency = () => scenarioLatencyMs() + 180 + Math.random() * 260;

  return {
    async listAccounts() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("offline")) throw new Error("模拟离线：无法连接本地服务");
      return structuredClone(accounts);
    },
    async accountTargetIsLan(baseUrl: string) {
      // Mirrors the Rust classifier closely enough for preview: loopback,
      // private ranges and mDNS names are LAN; everything else is public.
      const host = baseUrl.trim().toLowerCase();
      return (
        host.includes("localhost") ||
        host.includes("127.0.0.1") ||
        host.includes("192.168.") ||
        host.includes("10.") ||
        /\.local(\/|:|$)/.test(host)
      );
    },
    async previewAgentImport() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      // The browser preview has no local agent files; an empty, honest scan
      // keeps the dialog's empty state reviewable.
      return {
        generatedAt: Date.now(),
        expiresAt: Date.now() + 120_000,
        sources: [],
        candidates: [],
      };
    },
    async agentImportLanConsent(_candidateId: string) {
      return null;
    },
    async commitAgentImport(_selections: AgentImportSelectionInput[]) {
      return [];
    },
    async getMagpieSettings() {
      return { enabled: false, baseUrl: null, ledgerDetected: false };
    },
    async setMagpieSettings(enabled: boolean, baseUrl: string | null) {
      return { enabled, baseUrl, ledgerDetected: false };
    },
    async syncMagpie() {
      return {
        applied: 0,
        pages: 0,
        mode: "ledger" as const,
        baseline: false,
        cursor: null,
      };
    },
    async resetMagpieCursor() {
      return {
        applied: 0,
        pages: 1,
        mode: "http" as const,
        baseline: true,
        cursor: "demo-cursor",
      };
    },
    async backfillMagpie() {
      return {
        applied: 0,
        pages: 0,
        mode: "backfill" as const,
        baseline: false,
        cursor: null,
      };
    },
    async clearMagpie() {
      return 0;
    },
    async magpieActivity(_days?: number): Promise<MagpieActivity> {
      const now = Math.floor(Date.now() / 1000);
      return {
        from: now - 30 * 86_400,
        to: now,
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
      };
    },
    async lanConsentBegin(baseUrl: string) {
      // Preview mirror of the consent flow: LAN targets get a one-time demo
      // token, everything else needs no consent.
      if (hasScenario("lan-fail")) throw new Error("模拟分类失败");
      const lan = await this.accountTargetIsLan(baseUrl);
      return lan ? `demo-consent-${Date.now()}` : null;
    },
    async createAccount(input: GenericOpenAiAccountInput) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("create-fail")) throw new Error("模拟创建失败");
      // A successful save whose first refresh could not reach the provider:
      // the account persists with an error state so the UI can show the
      // saved-but-unverified banner instead of claiming a connection.
      const unverified = hasScenario("create-unverified");
      const account: AccountViewModel = {
        id: `demo-${Date.now()}`,
        providerId: input.providerId,
        providerName: "OpenAI 兼容",
        label: input.label,
        status: unverified ? "error" : "healthy",
        freshness: "unknown",
        source: "OFFICIAL_API",
        lastUpdatedAt: Date.now(),
        snapshots: [],
        errorCode: unverified ? "ProviderUnavailable" : null,
        diagnostics: {
          status: unverified ? "failed" : "healthy",
          errorCode: unverified ? "ProviderUnavailable" : null,
          consecutiveFailures: unverified ? 1 : 0,
        },
      };
      accounts = [...accounts, account];
      return structuredClone(account);
    },
    async deleteAccount(accountId) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("delete-fail")) throw new Error("模拟删除失败");
      accounts = accounts.filter((account) => account.id !== accountId);
    },
    async updateAccountCredential(accountId: string) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("key-fail")) throw new Error("模拟密钥更新失败");
      const target = accounts.find((account) => account.id === accountId);
      if (!target) throw new Error("模拟账户不存在");
      if (hasScenario("key-reject")) {
        return {
          outcome: "rejected" as const,
          errorCode: "AuthRequired",
          retryAt: null,
          account: structuredClone(target),
        };
      }
      if (hasScenario("key-indeterminate")) {
        return {
          outcome: "validation_indeterminate" as const,
          errorCode: "RateLimited",
          retryAt: null,
          account: structuredClone(target),
        };
      }
      // A verified candidate is committed: the row leaves the recovery state.
      const healthy: AccountViewModel = {
        ...target,
        status: "healthy",
        freshness: "fresh",
        errorCode: null,
        errorMessage: null,
        diagnostics: { ...target.diagnostics, status: "healthy", errorCode: null },
      };
      accounts = accounts.map((account) => (account.id === accountId ? healthy : account));
      return {
        outcome: "validated_and_saved" as const,
        errorCode: null,
        retryAt: null,
        account: structuredClone(healthy),
      };
    },
    async localUsageSources() {
      return {
        sources: [
          {
            id: "claude-code",
            name: "Claude Code",
            directories: ["~/.claude/projects"],
            fileTypes: ["*.jsonl"],
            collected: ["时间戳", "会话 ID", "模型名", "项目标识", "四类 Token 计数"],
            neverCollected: ["提示词正文", "回复正文", "源码片段"],
            verified: true,
          },
          {
            id: "codex",
            name: "Codex CLI",
            directories: ["~/.codex/sessions"],
            fileTypes: ["*.jsonl"],
            collected: ["时间戳", "会话 ID", "模型名", "Token 计数（输入、输出、缓存读；缓存写仅在记录中存在时）"],
            neverCollected: ["提示词正文", "回复正文", "工作目录路径"],
            verified: false,
          },
          {
            id: "opencode",
            name: "OpenCode",
            directories: ["~/.local/share/opencode（或 $XDG_DATA_HOME/opencode）"],
            fileTypes: ["opencode.db、opencode-<渠道>.db"],
            collected: ["时间戳", "会话 ID", "模型名", "四类 Token 计数"],
            neverCollected: ["提示词正文", "回复正文", "消息内容与错误信息", "工作目录路径"],
            verified: false,
          },
        ],
        enabled: [...mockLocalUsageEnabled],
      };
    },
    async setLocalUsageSource(sourceId: string, enabled: boolean) {
      if (enabled) {
        if (!mockLocalUsageEnabled.includes(sourceId)) {
          mockLocalUsageEnabled.push(sourceId);
        }
      } else {
        mockLocalUsageEnabled = mockLocalUsageEnabled.filter((id) => id !== sourceId);
      }
    },
    async scanLocalUsage() {
      mockLocalUsageCleared = false;
      return [];
    },
    async localUsageSummary() {
      if (!hasScenario("local-usage") || mockLocalUsageEnabled.length === 0 || mockLocalUsageCleared) {
        return {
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
        };
      }
      return {
        days: [
          {
            dayStartUnix: Math.floor(Date.now() / 1000) - 86_400,
            model: "claude-sonnet",
            inputTokens: 1234,
            outputTokens: 234,
            cacheReadTokens: 50,
            cacheWriteTokens: 10,
            eventCount: 2,
          },
        ],
        totals: {
          dayStartUnix: 0,
          model: "total",
          inputTokens: 1234,
          outputTokens: 234,
          cacheReadTokens: 50,
          cacheWriteTokens: 10,
          eventCount: 2,
        },
        sourceCounts: [["claude-code", 2]] as Array<[string, number]>,
      };
    },
    async clearLocalUsage() {
      mockLocalUsageCleared = true;
      return 2;
    },
    async exportHistory() {
      return { path: "C:\mock\export.csv", rows: 0 };
    },
    async getProxy() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      return hasScenario("proxy-set") ? "http://127.0.0.1:7890" : null;
    },
    async setProxy(url: string | null) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (url !== null && !/^https?:\/\//.test(url)) {
        throw new Error("模拟代理地址无效");
      }
    },
    async getProxyRouting() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      return { domestic: "direct", international: "system" } as const;
    },
    async setProxyRouting(routing: import("../types").ProxyRouting) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("proxy-fail")) throw new Error("模拟分流保存失败");
      return routing;
    },
    async getSystemProxy(): Promise<SystemProxyView> {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      const inactive: SystemProxyView = {
        resolved: true,
        active: false,
        source: null,
        httpEndpoint: null,
        httpsEndpoint: null,
        bypassRules: 0,
        note: hasScenario("proxy-system-unresolved") ? "script_unresolved" : null,
      };
      if (!hasScenario("proxy-system")) return inactive;
      const endpoint = "http://127.0.0.1:7897";
      return {
        resolved: true,
        active: true,
        source: "auto_config",
        httpEndpoint: endpoint,
        httpsEndpoint: endpoint,
        bypassRules: 0,
        note: null,
      };
    },
    async getDockCollapsed() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      return hasScenario("dock-collapsed");
    },
    async setDockCollapsed(_collapsed: boolean) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("dock-fail")) throw new Error("模拟保存失败");
    },
    async lanTrustList() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      return hasScenario("lan-trust") ? ["http://127.0.0.1:4000/v1"] : [];
    },
    async lanTrustAdd() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
    },
    async lanTrustRemove() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("lan-trust-fail")) throw new Error("模拟移除失败");
    },
    async exportAccountConfig(accountIds?: string[]) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      const count = accountIds ? accountIds.length : accounts.length;
      return {
        path: "/mock/exports/tokenowl-accounts-20260101-000000-demo.json",
        accounts: count,
      };
    },
    async pickImportFile(): Promise<PickedImportFile | null> {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("import-pick-fail")) throw new Error("模拟读取备份文件失败");
      if (hasScenario("import-pick-cancel")) return null;
      return {
        fileName: "tokenowl-accounts-20260101-000000-demo.json",
        payload: JSON.stringify({
          schemaVersion: 1,
          exportedAt: 1_767_225_600,
          accounts: [
            {
              providerId: "deepseek",
              label: "Imported",
              baseUrl: "https://api.deepseek.com/v1",
            },
          ],
        }),
      };
    },
    async previewAccountImport(payload: string): Promise<AccountImportPreview> {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (payload.length > 256 * 1024) throw new Error("backup exceeds the import limit");
      let file: {
        schemaVersion?: number;
        exportedAt?: number;
        accounts?: Array<Record<string, unknown>>;
      };
      try {
        file = JSON.parse(payload);
      } catch {
        throw new Error("backup is not valid JSON");
      }
      if (file.schemaVersion !== 1) throw new Error("unsupported backup schemaVersion");
      const entries = (file.accounts ?? []).slice(0, 50).map((raw, index) => {
        const providerId = String(raw.providerId ?? "");
        const label = String(raw.label ?? "");
        const baseUrl = String(raw.baseUrl ?? "");
        const unknownProvider = providerId === "does-not-exist" || providerId.length === 0;
        const badUrl = !/^https?:\/\//.test(baseUrl);
        return {
          index,
          providerId,
          providerName: providerId,
          label,
          baseUrl,
          apiFormat: String(raw.apiFormat ?? "openai_compatible"),
          quotaEndpoint: (raw.quotaEndpoint as string | undefined) ?? null,
          usageEndpoint: (raw.usageEndpoint as string | undefined) ?? null,
          balanceEndpoint: (raw.balanceEndpoint as string | undefined) ?? null,
          importable: !unknownProvider && !badUrl && label.length > 0,
          reason: unknownProvider
            ? "unknown provider id"
            : badUrl
              ? "base URL must be an absolute http or https URL"
              : null,
          alreadyExists: false,
        };
      });
      return { schemaVersion: 1, exportedAt: file.exportedAt ?? 0, entries };
    },
    async testAccountEndpoints(accountId: string): Promise<EndpointTestView> {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      const account = accounts.find((item) => item.id === accountId);
      const kinds = ["models", "quota"];
      return {
        accountId,
        providerId: account?.providerId.split(":")[0] ?? "unknown",
        baseHost: "api.example.test",
        customEndpoint: false,
        testedAt: Math.floor(Date.now() / 1000),
        probes: kinds.map((kind, index) => ({
          kind,
          outcome: index === 0 ? "ok" : "auth",
          httpStatus: index === 0 ? 200 : 401,
          errorCode: index === 0 ? null : "AuthRequired",
          retryAt: null,
          latencyMs: 40 + index * 12,
        })),
      };
    },
    async diagnosticsPreview() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      const json = JSON.stringify(
        {
          schemaVersion: 1,
          app: { version: "1.5.0", os: "preview", arch: "demo" },
          accounts: accounts.map((account) => ({
            providerId: account.providerId.split(":")[0],
            wireFormat: "openai-compatible",
            endpointKinds: ["models"],
          })),
          settings: { proxyConfigured: false },
        },
        null,
        2,
      );
      return {
        token: hasScenario("diagnostics-stale") ? "1111111111111111" : "0000000000000000",
        generatedAt: Math.floor(Date.now() / 1000),
        json,
      };
    },
    async exportDiagnostics(expectedToken: string): Promise<DiagnosticsExportResult> {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (expectedToken !== "0000000000000000") throw new Error("诊断内容已变化");
      return {
        path: "/mock/exports/tokenowl-diagnostics-20260101-000000-demo.json",
        bytes: 512,
      };
    },
    async getRefreshSettings() {
      return { ...refreshSettings };
    },
    async setRefreshSettings(settings) {
      refreshSettings = { ...settings };
    },
    async refresh(accountId) {
      await new Promise((resolve) => setTimeout(resolve, latency() + 220));
      if (hasScenario("refresh-fail")) throw new Error("模拟刷新失败：上游 503");
      const fresh = demoAccounts(Date.now());
      accounts = fresh.map((account, index) => {
        if (index === 2 && accountId !== "demo-backup") {
          return accounts.find((item) => item.id === account.id) ?? account;
        }
        return account;
      });
      if (accountId) {
        return structuredClone(accounts.filter((account) => account.id === accountId));
      }
      return structuredClone(accounts);
    },
    async checkForUpdate() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("update-fail")) throw new Error("模拟更新检查失败");
      if (hasScenario("update-available")) {
        return { version: "1.5.0", notes: "模拟更新说明", publishedAt: new Date().toISOString() };
      }
      return null;
    },
    async installUpdate() {
      if (hasScenario("install-fail")) throw new Error("模拟安装失败");
    },
    async listNotifications(limit?: number) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("notifications-fail")) throw new Error("模拟通知读取失败");
      return structuredClone(notifications.slice(0, limit ?? 50));
    },
    async markNotificationsRead(ids?: string[]) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("notifications-mark-fail")) throw new Error("模拟标记已读失败");
      const now = Date.now();
      notifications = notifications.map((notification) =>
        ids && ids.length > 0
          ? ids.includes(notification.id) && notification.readAt === null
            ? { ...notification, readAt: now }
            : notification
          : { ...notification, readAt: notification.readAt ?? now },
      );
    },
    async getNotificationPreferences() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("prefs-load-fail")) throw new Error("模拟偏好读取失败");
      return structuredClone(preferences);
    },
    async setNotificationPreferences(prefs: NotificationPreferencesViewModel) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("prefs-fail")) throw new Error("模拟偏好保存失败");
      preferences = { ...prefs };
    },
    async historySummary(days?: number) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("history-fail")) throw new Error("模拟历史读取失败");
      const summary = demoHistory(Date.now());
      return structuredClone({ ...summary, rangeDays: days ?? summary.rangeDays });
    },
    async manifestProfiles() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      // Mirrors providers/builtin/*.yaml (same order as BUILTIN_MANIFESTS):
      // wire protocol decides which picker group a provider lands in, and
      // native protocols stay planned until their adapters land.
      const profile = (
        id: string,
        name: string,
        baseUrl: string,
        level: string,
        endpoints: ManifestProfileViewModel["endpoints"],
        options: Partial<
          Pick<
            ManifestProfileViewModel,
            "apiFormat" | "customBaseUrl" | "accountTypes" | "brand" | "variant"
          >
        > = {},
      ): ManifestProfileViewModel => ({
        id,
        name,
        baseUrl,
        apiFormat: "openai-compatible",
        customBaseUrl: false,
        source: "builtin",
        sourceFile: null,
        schemaVersion: 1,
        authMethods: ["api_key"],
        lastVerifiedAt: null,
        level,
        accountTypes: ["api"],
        quotaUnits: ["token"],
        targetWindows: ["provider-defined"],
        endpoints,
        ...options,
      });
      const profiles: ManifestProfileViewModel[] = [
        // Mirrors the corrected providers/builtin/*.yaml values: OpenAI's
        // admin Usage API needs admin scope plus required query timestamps,
        // so its honest level is L2 (models + health), not the fabricated
        // L4 /v1/usage + /v1/quota probes that always 404'd.
        profile("openai", "OpenAI", "https://api.openai.com/v1", "L2", {
          models: "/v1/models",
        }),
        profile("anthropic", "Anthropic", "https://api.anthropic.com/v1", "L2", {
          models: "/v1/models",
        }, { apiFormat: "anthropic", accountTypes: ["subscription", "api"], brand: "anthropic" }),
        profile("gemini", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta", "L2", {
          models: "/v1beta/models",
        }, { apiFormat: "google-ai", accountTypes: ["api"], brand: "gemini" }),
        profile("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", "L4", {
          models: "/models",
          usage: "/key",
        }),
        profile("deepseek", "DeepSeek", "https://api.deepseek.com/v1", "L3", {
          models: "/models",
          balance: "/user/balance",
        }),
        profile("qwen", "Qwen / Alibaba", "https://dashscope.aliyuncs.com/api/v1", "L1", {
          models: "/models",
        }),
        profile("kimi", "Kimi / Moonshot", "https://api.moonshot.cn/v1", "L3", {
          models: "/models",
          balance: "/users/me/balance",
        }, { brand: "kimi", variant: "国内版" }),
        profile("minimax", "MiniMax", "https://api.minimax.chat/v1", "L2", {
          models: "/models",
        }),
        profile("zhipu", "Zhipu / GLM", "https://open.bigmodel.cn/api/paas/v4", "L2", {
          models: "/models",
        }, { brand: "zhipu", variant: "国内版" }),
        profile("zhipu-international", "Zhipu / GLM 国际版", "https://api.z.ai/api/paas/v4", "L2", {
          models: "/models",
        }, { brand: "zhipu", variant: "国际版" }),
        profile("kimi-international", "Kimi 国际版", "https://api.moonshot.ai/v1", "L2", {
          models: "/models",
        }, { brand: "kimi", variant: "国际版" }),
        profile("doubao", "Doubao / Volcengine", "https://ark.cn-beijing.volces.com/api/v3", "L2", {}),
        profile("mistral", "Mistral", "https://api.mistral.ai/v1", "L2", {
          models: "/v1/models",
        }),
        profile("groq", "Groq", "https://api.groq.com/openai/v1", "L2", {
          models: "/models",
        }),
        profile("xai", "xAI", "https://api.x.ai/v1", "L2", {
          models: "/v1/models",
        }),
        // `/user/info` was retired on 2026-08-14 with no replacement: the
        // models probe is the whole surface, as in the shipped manifest.
        profile("siliconflow", "SiliconFlow", "https://api.siliconflow.cn/v1", "L2", {
          models: "/models",
        }),
        profile("stepfun", "StepFun", "https://api.stepfun.com/v1", "L2", {
          models: "/models",
        }),
        profile("baichuan", "Baichuan", "https://api.baichuan-ai.com/v1", "L2", {}),
        profile("01ai", "01.AI", "https://api.lingyiwanwu.com/v1", "L2", {
          models: "/v1/models",
        }),
        profile("360", "360", "https://api.360.cn/v1", "L2", {}),
        profile("new-api", "New API", "https://your-gateway.example", "L2", {
          models: "/v1/models",
        }, { customBaseUrl: true }),
        profile("one-api", "One API", "https://your-gateway.example", "L2", {
          models: "/v1/models",
        }, { customBaseUrl: true }),
        profile("litellm", "LiteLLM", "https://your-gateway.example", "L2", {
          models: "/v1/models",
        }, { customBaseUrl: true }),
        // OpenAI-compatible entries for providers whose native protocol is
        // also offered: verified against the official docs (Gemini documents
        // /models on the compatibility base; Anthropic documents chat only).
        profile("gemini-openai", "Google Gemini (OpenAI 兼容)", "https://generativelanguage.googleapis.com/v1beta/openai", "L2", {
          models: "/models",
        }, { brand: "gemini", variant: "OpenAI 兼容" }),
        profile("anthropic-openai", "Anthropic (OpenAI 兼容)", "https://api.anthropic.com/v1", "L2", {
          models: "/v1/models",
        }, { brand: "anthropic", variant: "OpenAI 兼容" }),
      ];
      return {
        profiles,
        skipped: hasScenario("manifest-skipped")
          ? ["broken.yaml: 缺少必填字段 provider", "old-pack.yaml: 版本不受支持"]
          : [],
        community: [],
      };
    },
    async providerMatrix() {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("matrix-fail")) throw new Error("模拟能力矩阵读取失败");
      const row = (
        id: string,
        name: string,
        level: string | null,
        accountTypes: string[],
        quotaUnits: string[],
        targetWindows: string[],
        priority: string,
        implemented = true,
      ): ProviderMatrixRowViewModel => ({
        id,
        name,
        apiFormat: "openai-compatible",
        authMethods: ["api_key"],
        schemaVersion: 1,
        lastVerifiedAt: null,
        contractVerified: implemented,
        level,
        accountTypes,
        quotaUnits,
        targetWindows,
        priority,
        implemented,
      });
      return [
        // Mirror the corrected manifests: OpenAI's Usage/Cost admin APIs need
        // admin scope + query timestamps (honest L2); Anthropic's quota
        // surface is the models probe plus ratelimit headers (L2).
        row("openai", "OpenAI", "L2", ["api"], ["token"], ["provider-defined"], "P0"),
        row("anthropic", "Anthropic", "L2", ["subscription", "api"], ["token"], ["provider-defined"], "P0"),
        row("openrouter", "OpenRouter", "L4", ["prepaid", "api"], ["currency", "token"], ["balance", "usage"], "P0"),
        row("deepseek", "DeepSeek", "L3", ["prepaid", "api"], ["currency", "token"], ["balance", "usage"], "P0"),
        row("qwen", "Qwen / Alibaba", "L1", ["coding", "token", "api"], ["token"], ["provider-defined"], "P0"),
        row("kimi", "Kimi / Moonshot", "L3", ["subscription", "api"], ["token", "balance"], ["5h", "7d", "balance"], "P0"),
        row("gemini", "Google Gemini", "L3", ["subscription", "api"], ["quota", "token"], ["provider-defined"], "P0"),
        row("minimax", "MiniMax", "L2", ["coding", "api"], ["token", "credit"], ["provider-defined"], "P0"),
        row("new-api", "New API", null, ["gateway"], ["custom"], ["custom"], "P0", false),
        row("litellm", "LiteLLM", null, ["gateway"], ["custom"], ["custom"], "P0", false),
        row("zhipu", "Zhipu / GLM", null, ["subscription", "api"], ["quota", "token"], ["provider-defined"], "P1", false),
        row("groq", "Groq", null, ["api"], ["request", "token", "rate"], ["hourly", "provider-defined"], "P1", false),
        row("xai", "xAI", null, ["api"], ["currency", "token"], ["billing"], "P1", false),
        row("iflytek", "iFlytek", null, ["api"], ["quota", "points"], ["provider-defined"], "P2", false),
      ];
    },
    async historyBreakdown(days?: number) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("history-fail")) throw new Error("模拟历史读取失败");
      const range = days ?? 30;
      const summary = demoHistory(Date.now());
      const rand = mulberry32(42);
      const roster: Array<{ id: string; label: string; weight: number }> = [
        { id: "demo-primary", label: "OpenAI 官方", weight: 0.42 },
        { id: "demo-relay", label: "公司中转站", weight: 0.28 },
        { id: "demo-multi", label: "多端点网关", weight: 0.22 },
        { id: "demo-backup", label: "备用网关", weight: 0.08 },
      ];
      return summary.days
        .filter((day) => day.hasData && day.tokens > 0)
        .slice(-range)
        .map((day) => ({
          dayStart: day.dayStart,
          accounts: roster
            .map((member) => ({
              accountId: member.id,
              label: member.label,
              tokens: Math.round(day.tokens * member.weight * (0.85 + rand() * 0.3)),
              cost:
                day.cost !== null
                  ? Math.round((day.cost ?? 0) * member.weight * 100) / 100
                  : null,
              currency: day.currency,
            }))
            .filter((entry) => entry.tokens > 0),
        }));
    },
    async usageWindows(accountId?: string) {
      await new Promise((resolve) => setTimeout(resolve, latency()));
      if (hasScenario("usage-fail")) throw new Error("模拟用量读取失败");
      void accountId;
      const now = Date.now();
      const rand = mulberry32(Math.floor(now / 3_600_000));
      const window = (tokens: number, cost: number, hasData: boolean) => ({
        tokens,
        cost: hasData && cost > 0 ? cost : null,
        currency: hasData && cost > 0 ? "¥" : null,
        hasData,
      });
      const usage: UsageWindowsViewModel = emptyPreview
        ? {
            hours2: window(0, 0, false),
            hours24: window(0, 0, false),
            days30: window(0, 0, false),
          }
        : {
            hours2: window(Math.round(30_000 + rand() * 90_000), Math.round(rand() * 40) / 100, true),
            hours24: window(Math.round(600_000 + rand() * 900_000), Math.round(rand() * 500) / 100, true),
            days30: window(Math.round(18_000_000 + rand() * 8_000_000), 380 + Math.round(rand() * 100) / 100, true),
          };
      return usage;
    },
  };
}
