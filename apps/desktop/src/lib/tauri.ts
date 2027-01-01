import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AccountConfigExportResult,
  AccountImportPreview,
  AccountViewModel,
  AgentImportItemResult,
  AgentImportPreview,
  AgentImportSelectionInput,
  MagpieActivity,
  MagpieActivityFilters,
  MagpieSettings,
  MagpieSyncResult,
  DiagnosticsExportResult,
  DiagnosticsPreview,
  EndpointTestView,
  CredentialUpdateResult,
  LocalUsageSourceView,
  LocalUsageSummary,
  HistoryExportResult,
  PickedImportFile,
  DashboardBridge,
  GenericOpenAiAccountInput,
  HistoryDayBreakdownViewModel,
  HistorySummaryViewModel,
  NotificationPreferencesViewModel,
  NotificationViewModel,
  ProviderMatrixRowViewModel,
  ProxyRouting,
  SystemProxyView,
  RefreshSettings,
  UpdateInfo,
  UsageWindowsViewModel,
  ManifestProfilesViewModel,
} from "../types";

/** Shape every Rust command rejects with: a stable category plus human-facing
 * text. Transport-level failures can still arrive as plain strings, so the
 * helpers below tolerate both shapes. */
export interface BridgeError {
  code: string;
  message: string;
}

/** Stable error category from a rejected IPC call, or null when the failure
 * did not come through the structured contract. */
export function bridgeErrorCode(error: unknown): string | null {
  if (typeof error === "object" && error !== null && "code" in error) {
    const code = (error as BridgeError).code;
    return typeof code === "string" ? code : null;
  }
  return null;
}

/** Human-facing text from a rejected IPC call, whatever shape it arrived in. */
export function bridgeErrorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (typeof error === "object" && error !== null && "message" in error) {
    const message = (error as BridgeError).message;
    if (typeof message === "string") return message;
  }
  return String(error);
}

/**
 * The frontend only knows semantic actions. Rust owns persistence, credentials,
 * network access, and DTO-to-view-model conversion behind these commands.
 */
export const tauriBridge: DashboardBridge = {  listAccounts: () => invoke<AccountViewModel[]>("accounts_list"),
  createAccount: (input: GenericOpenAiAccountInput) =>
    invoke<AccountViewModel>("accounts_create", { input }),
  accountTargetIsLan: (baseUrl: string) =>
    invoke<boolean>("account_target_is_lan", { baseUrl }),
  lanConsentBegin: (baseUrl: string) =>
    invoke<string | null>("lan_consent_begin", { baseUrl }),
  lanTrustList: () => invoke<string[]>("lan_trust_list"),
  lanTrustAdd: (url: string) => invoke<void>("lan_trust_add", { url }),
  lanTrustRemove: (url: string) => invoke<void>("lan_trust_remove", { url }),
  previewAgentImport: () => invoke<AgentImportPreview>("agent_import_preview"),
  agentImportLanConsent: (candidateId: string) =>
    invoke<string | null>("agent_import_lan_consent", { candidateId }),
  commitAgentImport: (selections: AgentImportSelectionInput[]) =>
    invoke<AgentImportItemResult[]>("agent_import_commit", { selections }),
  getMagpieSettings: () => invoke<MagpieSettings>("magpie_settings_get"),
  setMagpieSettings: (enabled: boolean, baseUrl: string | null) =>
    invoke<MagpieSettings>("magpie_settings_set", { enabled, baseUrl }),
  syncMagpie: () => invoke<MagpieSyncResult>("magpie_sync"),
  resetMagpieCursor: () => invoke<MagpieSyncResult>("magpie_reset_cursor"),
  backfillMagpie: (period?: "7d" | "30d") =>
    invoke<MagpieSyncResult>("magpie_backfill", period ? { period } : undefined),
  clearMagpie: () => invoke<number>("magpie_clear"),
  magpieActivity: (days?: number, filters?: MagpieActivityFilters) => {
    const args: Record<string, string | number> = {};
    if (days) args.days = days;
    if (filters?.agent) args.agent = filters.agent;
    if (filters?.provider) args.provider = filters.provider;
    if (filters?.model) args.model = filters.model;
    if (filters?.limit) args.limit = filters.limit;
    return invoke<MagpieActivity>(
      "magpie_activity",
      Object.keys(args).length > 0 ? args : undefined,
    );
  },
  deleteAccount: (accountId: string) => invoke<void>("accounts_delete", { accountId }),
  updateAccountCredential: (accountId: string, apiKey: string) =>
    invoke<CredentialUpdateResult>("accounts_update_credential", { accountId, apiKey }),
  refresh: (accountId?: string) =>
    invoke<AccountViewModel[]>("accounts_refresh", accountId ? { accountId } : undefined),
  getRefreshSettings: () => invoke<RefreshSettings>("refresh_settings_get"),
  setRefreshSettings: (settings: RefreshSettings) =>
    invoke<void>("refresh_settings_set", {
      adaptive: settings.adaptive,
      cadenceMinutes: settings.cadenceMinutes,
    }),
  checkForUpdate: () => invoke<UpdateInfo | null>("updater_check"),
  installUpdate: () => invoke<void>("updater_install"),
  listNotifications: (limit?: number) =>
    invoke<NotificationViewModel[]>("notifications_list", limit ? { limit } : undefined),
  markNotificationsRead: (ids?: string[]) =>
    invoke<void>("notifications_mark_read", ids && ids.length > 0 ? { ids } : undefined),
  getNotificationPreferences: () =>
    invoke<NotificationPreferencesViewModel>("notification_preferences_get"),
  setNotificationPreferences: (prefs: NotificationPreferencesViewModel) =>
    invoke<void>("notification_preferences_set", { prefs }),
  historySummary: (days?: number, accountId?: string) => {
    const params: Record<string, string | number> = {};
    if (days) params.days = days;
    if (accountId) params.accountId = accountId;
    return invoke<HistorySummaryViewModel>(
      "history_summary",
      Object.keys(params).length > 0 ? params : undefined,
    );
  },
  historyBreakdown: (days?: number) =>
    invoke<HistoryDayBreakdownViewModel[]>(
      "history_breakdown",
      days ? { days } : undefined,
    ),
  manifestProfiles: () => invoke<ManifestProfilesViewModel>("manifest_profiles"),
  providerMatrix: () =>
    invoke<ProviderMatrixRowViewModel[]>("provider_matrix"),
  usageWindows: (accountId?: string) =>
    invoke<UsageWindowsViewModel>("usage_windows", accountId ? { accountId } : undefined),
  getProxy: () => invoke<string | null>("proxy_get"),
  setProxy: (url: string | null) => invoke<void>("proxy_set", { url }),
  getProxyRouting: () => invoke<ProxyRouting>("proxy_routing_get"),
  setProxyRouting: (settings: ProxyRouting) =>
    invoke<ProxyRouting>("proxy_routing_set", {
      domestic: settings.domestic,
      international: settings.international,
    }),
  getSystemProxy: () => invoke<SystemProxyView>("proxy_system_get"),
  localUsageSources: () => invoke<LocalUsageSourceView>("local_usage_sources_get"),
  setLocalUsageSource: (sourceId: string, enabled: boolean) =>
    invoke<void>("local_usage_source_set", { sourceId, enabled }),
  scanLocalUsage: () => invoke<unknown[]>("local_usage_scan").then(() => []),
  localUsageSummary: (days?: number) =>
    invoke<LocalUsageSummary>("local_usage_summary", days ? { days } : undefined),
  clearLocalUsage: () => invoke<number>("local_usage_clear"),
  exportHistory: (format: "csv" | "json") =>
    invoke<HistoryExportResult>("history_export", { format }),
  exportAccountConfig: (accountIds?: string[]) =>
    invoke<AccountConfigExportResult>(
      "accounts_export_config",
      accountIds ? { accountIds } : undefined,
    ),
  pickImportFile: () => invoke<PickedImportFile | null>("accounts_import_pick_file"),
  previewAccountImport: (payload: string) =>
    invoke<AccountImportPreview>("accounts_import_preview", { payload }),
  testAccountEndpoints: (accountId: string) =>
    invoke<EndpointTestView>("account_endpoint_test", { accountId }),
  diagnosticsPreview: () => invoke<DiagnosticsPreview>("diagnostics_preview"),
  exportDiagnostics: (expectedToken: string) =>
    invoke<DiagnosticsExportResult>("diagnostics_export", { expectedToken }),
  getDockCollapsed: () => invoke<boolean>("dock_state_get"),
  setDockCollapsed: (collapsed: boolean) =>
    invoke<void>("dock_state_set", { collapsed }),
};

/** Project homepage; the Rust opener command opens the same URL. */
export const PROJECT_URL = "https://github.com/Aswellle/TokenOwl";

/** Window-shell actions that stay in Rust so capabilities stay narrow. */
export const shell = {
  openDashboard: () => invoke<void>("open_dashboard"),
  hideDashboard: () => invoke<void>("hide_dashboard"),
  minimizeDashboard: () => invoke<void>("minimize_dashboard"),
  /** Starts an OS window drag from the titlebar's non-interactive area. */
  startDashboardDrag: () => getCurrentWindow().startDragging(),
  /** Restores the default size on demand. */
  resetDashboardSize: () => invoke<void>("reset_dashboard_window"),
  /**
   * A double click on a non-interactive area: any non-default size restores
   * the shipped default, and a window already at the default maximizes. Rust
   * owns the decision so the cycle cannot drift from the configured geometry.
   */
  titlebarDoubleClick: () => invoke<void>("titlebar_double_click"),
  showBubble: () => invoke<void>("show_bubble"),
  /**
   * Re-applies the bubble window's tool-window style and 56×56 size after the
   * shell's own flag writes settle; Rust-side detail, frontend just fires it
   * whenever the bubble becomes visible.
   */
  stabilizeBubbleWindow: () => invoke<void>("stabilize_bubble_window"),
  persistBubblePosition: () => invoke<void>("persist_bubble_position"),
  openProjectPage: () => {
    if (isTauri()) return invoke<void>("open_project_page");
    // Plain-browser preview has no IPC; fall back to a normal new tab so the
    // dock link stays functional outside the desktop shell.
    window.open(PROJECT_URL, "_blank", "noopener,noreferrer");
    return Promise.resolve();
  },
};

/** True when running inside the Tauri webview (as opposed to a plain browser). */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Registers a native event listener, retrying briefly when registration
 * loses the webview startup race. A silently failed registration is
 * permanent — the window keeps stale data until restart with nothing in
 * any log — so the last failure is warned and the promise resolves to
 * `null` instead of a dispose function. The plain-browser preview has no
 * native event layer at all and resolves to `null` without retrying.
 */
export async function listenWithRetry(
  event: string,
  handler: () => void,
  attempts = 5,
): Promise<(() => void) | null> {
  if (!isTauri()) return null;
  for (let attempt = 0; attempt < attempts; attempt++) {
    try {
      const unlisten = await listen(event, handler);
      return unlisten;
    } catch (error) {
      if (!isTauri() || attempt === attempts - 1) {
        console.warn(`[tokenowl] could not listen for ${event}`, error);
        return null;
      }
      await new Promise((resolve) => window.setTimeout(resolve, 250 * (attempt + 1)));
    }
  }
  return null;
}

/**
 * Which window this webview instance renders. The bubble window mounts the
 * compact BubbleView; everything else gets the full dashboard.
 */
export function windowMode(): "main" | "bubble" | "browser" {
  // Browser preview override: `?window=bubble` renders the collapsed bubble
  // inside the page so the design stays reviewable outside the desktop shell.
  if (!isTauri()) {
    return new URLSearchParams(window.location.search).get("window") === "bubble"
      ? "bubble"
      : "browser";
  }
  try {
    return getCurrentWindow().label === "bubble" ? "bubble" : "main";
  } catch {
    return "main";
  }
}
