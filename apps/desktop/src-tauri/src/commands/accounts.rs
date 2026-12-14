//! Account command surface, split out of the former single-file module.

use super::{
    AccountMetadata, AccountViewDto, AnthropicAdapter, AppHandle, Arc, AuthMethod, CredentialStore,
    DataSource, Deserialize, Emitter, Error, Freshness, FreshnessPolicy, GoogleAiAdapter, HashMap,
    HealthGrade, LanConsentRecord, LocalRepository, OpenAiCompatibleAdapter,
    OpenAiCompatibleConfig, PathBuf, ProviderError, QuotaUnit, RefreshStatus, Serialize,
    SnapshotStatus, SnapshotViewDto, State, StorageError, authorize_lan_target, is_loopback_host,
    load_lan_trusts, notify_account_events, proxy_routing_from, proxy_setting, refresh_account,
    remaining_ratio, resolves_to_lan, unix_seconds, worst_grade,
};
use crate::networking::ProxyState;

pub(super) const DEFAULT_QUOTA_ENDPOINT: &str = "/usage";

/// Longest accepted account label, counted in characters (not bytes) so a
/// CJK label is not rejected earlier than a Latin one. The import preview and
/// the create path share this bound; otherwise a hand-crafted IPC call could
/// persist a label the import flow itself would refuse.
pub(super) const MAX_ACCOUNT_LABEL_CHARS: usize = 64;

#[derive(Clone)]
pub struct AppRuntime {
    pub database_path: PathBuf,
    pub credentials: CredentialStore,
    pub adapter: OpenAiCompatibleAdapter,
    pub anthropic: AnthropicAdapter,
    pub google: GoogleAiAdapter,
    pub freshness_policy: FreshnessPolicy,
    /// Application data directory; hosts the community-provider pack folder.
    pub data_dir: PathBuf,
    /// Session-scoped LAN confirmation tokens (see [`LanConsentLedger`]).
    pub(crate) lan_consents: LanConsentLedger,
    /// Per-account single-flight gate across every refresh entrance.
    pub(crate) refresh_gate: InFlightGate,
    /// Live proxy routing shared by every adapter: a settings change takes
    /// effect on the next request instead of at the next launch.
    pub proxy_state: Arc<ProxyState>,
    /// Short-lived handles connecting an import preview to its commit.
    pub(crate) import_previews: crate::importers::coordinator::ImportPreviewStore,
}

/// Per-account single-flight gate across the refresh entrances (background
/// loop, UI manual refresh, global hotkey). A request for an account that is
/// already being refreshed is merged away — the in-flight run's outcome
/// serves both — instead of racing two requests against the same provider
/// and letting the slower, older answer overwrite the newer one.
#[derive(Default, Clone)]
pub(crate) struct InFlightGate {
    held: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl InFlightGate {
    /// Acquires the account, or returns `false` when another refresh holds
    /// it. Clones share the same underlying set, so runtime copies cannot
    /// race past each other.
    pub(super) fn try_acquire(&self, account_id: &str) -> bool {
        // A panic elsewhere while the lock was held must not wedge every
        // future refresh into a second panic: the set has no invariant a
        // poisoned guard could leave broken, so recover the data instead.
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(account_id.to_owned())
    }

    pub(super) fn release(&self, account_id: &str) {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(account_id);
    }
}

/// Holds one account's refresh slot for the refresh task's whole lifetime.
///
/// Releasing is bound to scope instead of to a call at the end of the happy
/// path: dropping the lease — on success, on error, or through the unwind
/// of a panicking task — always frees the account, so one crashed refresh
/// can never wedge that account's gate shut forever. The lease carries only
/// the account id; no mutex guard ever lives across an `await`.
pub(super) struct RefreshLease<'a> {
    pub(super) gate: &'a InFlightGate,
    pub(super) account_id: String,
}

impl RefreshLease<'_> {
    /// Acquires the account's refresh slot, or `None` when a refresh is
    /// already in flight. The returned lease releases the slot on drop.
    pub(super) fn acquire<'a>(
        gate: &'a InFlightGate,
        account_id: &str,
    ) -> Option<RefreshLease<'a>> {
        gate.try_acquire(account_id).then(|| RefreshLease {
            gate,
            account_id: account_id.to_owned(),
        })
    }
}

impl Drop for RefreshLease<'_> {
    fn drop(&mut self) {
        self.gate.release(&self.account_id);
    }
}

/// Session-scoped, one-time LAN consent tokens.
///
/// A token binds one confirmation to one normalized target URL: it expires
/// quickly, is consumed by the first account created with it, and a changed
/// URL invalidates it. The ledger is deliberately in-memory — consent is a
/// per-session UI contract, not persisted state. What the token proves is
/// that the frontend ran the confirmation flow before `accounts_create`; it
/// is not a defense against a compromised renderer, which could call
/// `lan_consent_begin` itself. The real boundary stays in Rust: creation
/// re-classifies the target and refuses LAN targets without a valid token.
///
/// The inner map sits behind an `Arc` so clones of [`AppRuntime`] share one
/// ledger instead of splitting it into parallel token spaces.
#[derive(Default, Clone)]
pub(crate) struct LanConsentLedger {
    pub(super) issued: std::sync::Arc<std::sync::Mutex<HashMap<String, LanConsentRecord>>>,
}

impl AppRuntime {
    pub fn new(database_path: impl Into<PathBuf>) -> Result<Self, String> {
        Self::new_with_service(database_path, CredentialStore::default())
    }

    /// [`Self::new`] with an explicit credential store. Tests isolate each
    /// instance under its own service namespace so parallel test runs cannot
    /// see each other's keyring entries.
    pub fn new_with_service(
        database_path: impl Into<PathBuf>,
        credentials: CredentialStore,
    ) -> Result<Self, String> {
        let database_path = database_path.into();
        let data_dir = database_path
            .parent()
            .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
        if let Some(parent) = database_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let repository =
            LocalRepository::open(&database_path).map_err(|error| error.to_string())?;
        // The proxy URL (which may embed proxy credentials) lives in the OS
        // credential store under its own reference, so it never lands in
        // SQLite or a log. A keyring failure leaves the custom route without
        // a URL — availability beats guessing at a half-read secret.
        let proxy = proxy_setting(&credentials);
        // Region routing is a non-secret preference and lives in settings.
        let proxy_state = Arc::new(ProxyState::new(proxy_routing_from(&repository), proxy));
        let adapter = OpenAiCompatibleAdapter::with_shared_proxy(
            OpenAiCompatibleConfig::default(),
            Arc::clone(&proxy_state),
        )
        .map_err(|error| error.to_string())?;
        let anthropic = AnthropicAdapter::with_shared_proxy(
            OpenAiCompatibleConfig::default(),
            Arc::clone(&proxy_state),
        )
        .map_err(|error| error.to_string())?;
        let google = GoogleAiAdapter::with_shared_proxy(
            OpenAiCompatibleConfig::default(),
            Arc::clone(&proxy_state),
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            database_path,
            credentials,
            adapter,
            anthropic,
            google,
            data_dir,
            lan_consents: LanConsentLedger::default(),
            refresh_gate: InFlightGate::default(),
            proxy_state,
            import_previews: crate::importers::coordinator::ImportPreviewStore::default(),
            freshness_policy: FreshnessPolicy {
                fresh_for: std::time::Duration::from_secs(600),
                stale_after: std::time::Duration::from_secs(1800),
                hard_expire_after: std::time::Duration::from_secs(86_400),
            }
            .normalized(),
        })
    }

    /// Startup hook: retries credential deletions a previous run could not
    /// finish. Best-effort — failures stay queued for the next launch.
    pub fn run_startup_cleanup(&self) {
        run_credential_cleanup_sweep(self);
    }

    /// The configured cadence ceiling and fallback: an explicit user choice,
    /// else the freshness policy's own refresh target.
    pub fn refresh_cadence(&self) -> std::time::Duration {
        match self.repository() {
            Ok(repository) => self.refresh_cadence_from(&repository),
            Err(_) => self.freshness_policy.refresh_cadence(),
        }
    }

    fn refresh_cadence_from(&self, repository: &LocalRepository) -> std::time::Duration {
        super::refresh::cadence(
            self.freshness_policy.refresh_cadence(),
            super::refresh::refresh_settings(repository),
        )
    }

    /// The shortest refresh interval any provider declares, clamped to the
    /// configured cadence. This is the background loop's *base* scan horizon;
    /// per-account due times come from [`Self::background_plan`].
    pub fn background_refresh_interval(&self) -> std::time::Duration {
        let ceiling = self.refresh_cadence();
        let Ok(repository) = self.repository() else {
            return ceiling;
        };
        let Ok(providers) = repository.providers() else {
            return ceiling;
        };
        match providers
            .iter()
            .map(|config| config.default_refresh)
            .filter(|interval| !interval.is_zero())
            .min()
        {
            Some(interval) => interval.clamp(super::refresh::MIN_REFRESH_INTERVAL, ceiling),
            None => ceiling,
        }
    }

    /// One account's current scheduling interval: the provider's declared
    /// default (or the cadence when it declares none), optionally adjusted by
    /// the opt-in adaptive policy.
    pub(crate) fn account_interval(
        &self,
        repository: &LocalRepository,
        account_id: &str,
        provider_id: &str,
        now: u64,
    ) -> std::time::Duration {
        let ceiling = self.refresh_cadence_from(repository);
        let base = repository
            .provider(provider_id)
            .ok()
            .flatten()
            .map(|config| config.default_refresh)
            .filter(|interval| !interval.is_zero())
            .map_or(ceiling, |interval| {
                interval.clamp(super::refresh::MIN_REFRESH_INTERVAL, ceiling)
            });
        let settings = super::refresh::refresh_settings(repository);
        let signals = if settings.adaptive {
            super::refresh::adaptive_signals(repository, account_id, now, self.freshness_policy)
        } else {
            super::refresh::AdaptiveSignals::default()
        };
        super::refresh::account_interval(base, ceiling, settings.adaptive, signals)
    }

    /// When this account is next scheduled to refresh, for the account view.
    /// Failure backoff wins; an account that never succeeded has no derivable
    /// time and returns `None` (its next attempt is the immediate next wave).
    fn next_refresh_at(
        &self,
        repository: &LocalRepository,
        account_id: &str,
        provider_id: &str,
        now: u64,
    ) -> Option<u64> {
        let state = repository.refresh_state(account_id).ok()?;
        if state.status == RefreshStatus::Failed {
            return state.next_attempt_at;
        }
        let interval = self.account_interval(repository, account_id, provider_id, now);
        state
            .last_success_at
            .map(|last| last.saturating_add(interval.as_secs()))
    }

    /// The background loop's next decision: which accounts are due and how
    /// long to sleep before re-evaluating.
    pub fn background_plan(
        &self,
        now: u64,
    ) -> Result<super::refresh::BackgroundPlan, CommandError> {
        super::refresh::background_plan(self, now)
    }

    pub(super) fn repository(&self) -> Result<LocalRepository, CommandError> {
        LocalRepository::open(&self.database_path).map_err(CommandError::from)
    }

    pub fn save_bubble_position(&self, x: f64, y: f64) -> Result<(), CommandError> {
        let repo = self.repository()?;
        let value = serde_json::json!({ "x": x, "y": y });
        repo.set_setting("bubble_position", &value)?;
        Ok(())
    }

    pub fn load_bubble_position(&self) -> Result<Option<(f64, f64)>, CommandError> {
        let repo = self.repository()?;
        let value = repo.get_setting("bubble_position")?;
        match value {
            Some(v) => {
                let x = v
                    .get("x")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                let y = v
                    .get("y")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                Ok(Some((x, y)))
            }
            None => Ok(None),
        }
    }
}

#[derive(Debug, Error)]
pub enum CommandError {
    #[error("local storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("credential error: {0}")]
    Credential(#[from] crate::credentials::CredentialError),
    #[error("invalid account input: {0}")]
    InvalidInput(String),
}

impl CommandError {
    /// Stable, programmable category carried in every IPC error payload.
    /// The human-facing text stays in `Display`; the frontend branches on
    /// this code (e.g. `AuthExpired` offers the key-update action).
    pub(super) fn code(&self) -> &'static str {
        match self {
            CommandError::Storage(_) => "Storage",
            CommandError::Provider(error) => error.code.name(),
            CommandError::Credential(_) => "Credential",
            CommandError::InvalidInput(_) => "InvalidInput",
        }
    }
}

impl serde::Serialize for CommandError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("CommandError", 2)?;
        state.serialize_field("code", self.code())?;
        state.serialize_field("message", &self.to_string())?;
        state.end()
    }
}

impl From<CommandError> for String {
    fn from(error: CommandError) -> Self {
        error.to_string()
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenericOpenAiAccountInput {
    pub provider_id: String,
    pub label: String,
    pub base_url: String,
    pub api_key: String,
    pub quota_endpoint: Option<String>,
    pub usage_endpoint: Option<String>,
    pub balance_endpoint: Option<String>,
    /// One-time LAN confirmation token from `lan_consent_begin`; required
    /// exactly when Rust classifies the target as local-network.
    #[serde(default)]
    pub lan_consent_token: Option<String>,
    /// Wire format of a CUSTOM provider target: `openai_compatible` (the
    /// default), `anthropic`, or `gemini`. Built-in provider ids carry
    /// their format in the manifest and ignore this field.
    #[serde(default)]
    pub api_format: Option<String>,
}

impl std::fmt::Debug for GenericOpenAiAccountInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // This DTO carries the raw API key across IPC; a derived `Debug`
        // would print it into any log or error path that formats the input.
        // Only field presence is safe to show.
        formatter
            .debug_struct("GenericOpenAiAccountInput")
            .field("provider_id", &self.provider_id)
            .field("api_format", &self.api_format)
            .field("label", &self.label)
            .field("base_url", &self.base_url)
            .field("quota_endpoint", &self.quota_endpoint)
            .field("usage_endpoint", &self.usage_endpoint)
            .field("balance_endpoint", &self.balance_endpoint)
            .field(
                "lan_consent_token",
                &self.lan_consent_token.as_ref().map(|_| "<present>"),
            )
            .field("api_key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindowViewModel {
    pub window_type: Option<String>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaViewModel {
    pub id: String,
    pub metric_name: String,
    pub unit: String,
    pub currency: Option<String>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub window: Option<QuotaWindowViewModel>,
    pub observed_at: u64,
    pub source: String,
    pub freshness: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountViewModel {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub label: String,
    pub account_type: String,
    pub status: String,
    pub freshness: String,
    pub snapshots: Vec<QuotaViewModel>,
    pub source: Option<String>,
    pub last_updated_at: Option<u64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    /// Capability level of the provider's embedded manifest (L1..L4), `None`
    /// for custom accounts. Lets the UI explain an always-empty account as
    /// "no key-level quota published" instead of a failure.
    pub capability_level: Option<String>,
    /// Structured, secret-free view of the last refresh attempt: what ran,
    /// what failed, and when the next attempt lands.
    pub diagnostics: RefreshDiagnosticsViewModel,
}

/// Refresh diagnostics carried per account view. Only stable codes, HTTP
/// statuses, endpoint kinds, and timestamps cross the IPC boundary — never
/// URLs, headers, or response bodies.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshDiagnosticsViewModel {
    /// `idle` | `refreshing` | `healthy` | `failed`.
    pub status: String,
    pub error_code: Option<String>,
    pub http_status: Option<u16>,
    /// `models` | `quota` | `usage` | `balance` | `reset` when attributed.
    pub endpoint_kind: Option<String>,
    pub last_attempt_at: Option<u64>,
    pub last_success_at: Option<u64>,
    pub next_retry_at: Option<u64>,
    /// When the background loop plans to refresh this account next. Failure
    /// backoff takes precedence; the value is absent only when no schedule
    /// can be derived.
    pub next_scheduled_at: Option<u64>,
    pub consecutive_failures: u32,
}

impl RefreshDiagnosticsViewModel {
    fn from_state(state: &crate::domain::state::RefreshState) -> Self {
        let status = match state.status {
            crate::domain::state::RefreshStatus::Idle => "idle",
            crate::domain::state::RefreshStatus::Refreshing => "refreshing",
            crate::domain::state::RefreshStatus::Succeeded => "healthy",
            crate::domain::state::RefreshStatus::Failed => "failed",
        };
        Self {
            status: status.to_owned(),
            error_code: state.error_code.clone(),
            http_status: state.http_status,
            endpoint_kind: state.endpoint_kind.clone(),
            last_attempt_at: state.last_started_at,
            last_success_at: state.last_success_at,
            next_retry_at: state.next_attempt_at,
            next_scheduled_at: None,
            consecutive_failures: state.consecutive_failures,
        }
    }
}

#[tauri::command]
pub fn accounts_list(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Vec<AccountViewModel>, CommandError> {
    list_accounts(&state)
}

#[tauri::command]
pub async fn lan_consent_begin(
    base_url: String,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Option<String>, CommandError> {
    let trimmed = base_url.trim().to_owned();
    // Classification can hit DNS, so keep the blocking work off the async
    // runtime's workers.
    let target = trimmed.clone();
    let needs_consent = tauri::async_runtime::spawn_blocking(move || resolves_to_lan(&target))
        .await
        .map_err(|error| CommandError::InvalidInput(error.to_string()))?;
    if !needs_consent {
        return Ok(None);
    }
    Ok(Some(state.lan_consents.begin(&trimmed, unix_seconds())))
}

#[tauri::command]
pub async fn accounts_create(
    app: AppHandle,
    input: GenericOpenAiAccountInput,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<AccountViewModel, CommandError> {
    let account = create_account(&state, input).await?;
    let account_id = account.id.clone();
    // Best-effort first snapshot. A failed request keeps the account plus an explicit
    // refresh error state instead of dropping the account or inventing values.
    if let Err(error) = refresh_accounts(state.inner(), Some(&app), Some(account_id.clone())).await
    {
        tracing::warn!("initial refresh failed for account {account_id}: {error}");
    }
    list_accounts(&state)?
        .into_iter()
        .find(|item| item.id == account_id)
        .ok_or_else(|| CommandError::InvalidInput("created account could not be read".to_owned()))
}

/// Replaces an account's API key only after the provider has accepted the
/// candidate.
///
/// The candidate is written under a one-time keyring reference
/// (`{ref}/candidate/{nonce}`) and probed through the account's own adapter;
/// the stable reference is overwritten only on a verified verdict. Auth
/// rejections, network timeouts, rate limits, server outages, and keyring
/// failures are distinct outcomes, and every one of them leaves the previous
/// key in place. The candidate's deletion is queued before the probe and
/// cleared once it succeeds, so even a crash mid-rotation leaves the startup
/// sweep able to finish the cleanup.
#[tauri::command]
pub async fn accounts_update_credential(
    app: AppHandle,
    account_id: String,
    api_key: String,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<CredentialUpdateResult, CommandError> {
    let credentials = state.credentials.clone();
    rotate_account_credential_with(
        state.inner(),
        Some(&app),
        &account_id,
        &api_key,
        move |reference, secret| credentials.set(reference, secret),
    )
    .await
}

/// The result of a credential update. `outcome` is one of
/// `validated_and_saved` (the provider accepted the candidate and the stable
/// reference now carries it), `rejected` (the provider refused it), and
/// `validation_indeterminate` / `storage_failed` — in all of which the
/// previous key is untouched. `error_code` is the stable provider/credential
/// error kind where one exists; `account` carries the post-operation view
/// when one is readable.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialUpdateResult {
    pub outcome: &'static str,
    pub error_code: Option<String>,
    pub retry_at: Option<String>,
    pub account: Option<AccountViewModel>,
}

/// Keyring reference of one candidate credential. One-time: it exists only
/// for the probe request and is deleted afterwards, whatever the verdict.
pub(super) fn candidate_credential_ref(reference: &str) -> String {
    format!("{reference}/candidate/{}", nanoid::nanoid!(12))
}

/// Deletes the candidate credential reference and reconciles the cleanup
/// queue: a successful delete clears the entry queued before the probe, and
/// a failed delete re-records with the real store code so the startup sweep
/// finishes the job.
fn settle_candidate_deletion(runtime: &AppRuntime, candidate_ref: &str) {
    match runtime.credentials.delete(candidate_ref) {
        Ok(()) => {
            if let Ok(cleanup_repository) = runtime.repository()
                && let Err(remove_error) =
                    remove_pending_cleanup(&cleanup_repository, candidate_ref)
            {
                tracing::warn!("could not clear the queued candidate cleanup: {remove_error}");
            }
        }
        Err(error) => {
            if let Ok(cleanup_repository) = runtime.repository() {
                let _ = record_pending_cleanup(
                    &cleanup_repository,
                    candidate_ref,
                    cleanup_error_code(&error),
                    unix_seconds(),
                );
            }
        }
    }
}

/// The full rotation flow, split from the command so tests can drive it
/// without a Tauri `State`. `handle` only gates the event emission; the
/// credential boundaries are identical either way.
pub async fn rotate_account_credential(
    runtime: &Arc<AppRuntime>,
    handle: Option<&AppHandle>,
    account_id: &str,
    api_key: &str,
) -> Result<CredentialUpdateResult, CommandError> {
    let credentials = runtime.credentials.clone();
    rotate_account_credential_with(
        runtime,
        handle,
        account_id,
        api_key,
        move |reference, secret| credentials.set(reference, secret),
    )
    .await
}

/// [`rotate_account_credential`] with the candidate's keyring write injected,
/// so tests can exercise the store-failure branch without mocking the OS.
pub async fn rotate_account_credential_with(
    runtime: &Arc<AppRuntime>,
    handle: Option<&AppHandle>,
    account_id: &str,
    api_key: &str,
    set_candidate: impl Fn(&str, &str) -> Result<(), crate::credentials::CredentialError>,
) -> Result<CredentialUpdateResult, CommandError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(CommandError::InvalidInput(
            "api key must not be empty".to_owned(),
        ));
    }
    let repository = runtime.repository()?;
    let account = repository
        .account(account_id)?
        .ok_or_else(|| CommandError::InvalidInput("account not found".to_owned()))?;
    let reference = account.credential_ref.clone().ok_or_else(|| {
        CommandError::InvalidInput("account does not store a keyring credential".to_owned())
    })?;
    let config = repository
        .provider(&account.provider_id)?
        .ok_or_else(|| CommandError::InvalidInput("provider not found".to_owned()))?;

    let no_account =
        |outcome: &'static str, error_code: Option<String>, retry_at: Option<String>| {
            CredentialUpdateResult {
                outcome,
                error_code,
                retry_at,
                account: None,
            }
        };

    // A hostname that later resolves inward must not receive the candidate
    // key. Treat the guard exactly like any other probe that could not run:
    // the old credential stays in place and the outcome is indeterminate.
    let trusted = load_lan_trusts(&repository).unwrap_or_default();
    if let Err(error) = super::ensure_host_policy(&config, trusted).await {
        tracing::warn!(account = %account_id, code = %error.code.name(), "host policy blocked the credential probe");
        return uncommitted_result(
            runtime,
            "validation_indeterminate",
            error.code.name(),
            error.retry_at,
            account_id,
        );
    }

    // 1. The candidate rides its own one-time keyring reference. A store
    //    failure here ends the rotation before any request is spent.
    let candidate_ref = candidate_credential_ref(&reference);
    if let Err(error) = set_candidate(&candidate_ref, key) {
        return Ok(no_account(
            "storage_failed",
            Some(cleanup_error_code(&error).to_owned()),
            None,
        ));
    }
    // 2. The candidate's deletion is queued before it is probed: a crash or
    //    shutdown mid-rotation must leave a trace the startup sweep can
    //    finish instead of an orphaned keyring entry nothing points at. A
    //    completed deletion clears the entry below; `repository` is not used
    //    past this point, so it does not ride the await.
    if let Err(record_error) = record_pending_cleanup(
        &repository,
        &candidate_ref,
        CANDIDATE_CLEANUP_CODE,
        unix_seconds(),
    ) {
        tracing::warn!("could not queue the candidate cleanup: {record_error}");
    }
    // 3. Probe through the account's own adapter with the candidate
    //    reference; the stable reference is not read or written yet.
    let mut probe_config = config.clone();
    probe_config.credential_ref = Some(candidate_ref.clone());
    let verdict = crate::scheduler::probe_account_credential(
        &runtime.adapter,
        &runtime.anthropic,
        &runtime.google,
        &probe_config,
        &runtime.credentials,
    )
    .await;
    // 4. The candidate reference dies whatever the verdict was. A successful
    //    delete clears the queued entry; a failed delete stays queued with
    //    the real store code for the startup sweep.
    settle_candidate_deletion(runtime, &candidate_ref);

    match verdict {
        Ok(crate::scheduler::CredentialVerdict::Verified) => {
            commit_candidate(runtime, handle, account_id, key).await
        }
        Ok(crate::scheduler::CredentialVerdict::Rejected(error)) => {
            tracing::warn!(account = %account_id, code = %error.code.name(), "candidate credential rejected");
            Ok(uncommitted_result(
                runtime,
                "rejected",
                error.code.name(),
                error.retry_at,
                account_id,
            )?)
        }
        Ok(crate::scheduler::CredentialVerdict::Indeterminate(error)) => {
            tracing::warn!(account = %account_id, code = %error.code.name(), "candidate credential validation indeterminate");
            Ok(uncommitted_result(
                runtime,
                "validation_indeterminate",
                error.code.name(),
                error.retry_at,
                account_id,
            )?)
        }
        Err(error) => {
            tracing::warn!(account = %account_id, code = %error.code.name(), "candidate credential probe could not run");
            Ok(uncommitted_result(
                runtime,
                "validation_indeterminate",
                error.code.name(),
                None,
                account_id,
            )?)
        }
    }
}

/// The verified path: commit the candidate under the stable reference, then
/// refresh the account so the UI picks up real quota data. A failed commit
/// reports `storage_failed` with the previous key still in place.
async fn commit_candidate(
    runtime: &Arc<AppRuntime>,
    handle: Option<&AppHandle>,
    account_id: &str,
    key: &str,
) -> Result<CredentialUpdateResult, CommandError> {
    // The keyring replaces atomically: a failed set leaves the previous key
    // in the store.
    if let Err(error) = update_credential(runtime, account_id, key) {
        let code = match &error {
            CommandError::Credential(credential_error) => {
                cleanup_error_code(credential_error).to_owned()
            }
            _ => "Storage".to_owned(),
        };
        let view = list_accounts(runtime)?
            .into_iter()
            .find(|view| view.id == account_id);
        return Ok(CredentialUpdateResult {
            outcome: "storage_failed",
            error_code: Some(code),
            retry_at: None,
            account: view,
        });
    }
    // Post-commit refresh best-effort: the probe already proved the key; the
    // refresh brings real quota data into the UI.
    if let Err(error) = refresh_accounts(runtime, handle, Some(account_id.to_owned())).await {
        tracing::warn!("post-rotation refresh failed for account {account_id}: {error}");
    }
    let view = list_accounts(runtime)?
        .into_iter()
        .find(|view| view.id == account_id);
    Ok(CredentialUpdateResult {
        outcome: "validated_and_saved",
        error_code: None,
        retry_at: None,
        account: view,
    })
}

/// The result for every verdict that did NOT commit the candidate: the
/// stable reference still carries the old key, and the account view reflects
/// the pre-rotation state.
fn uncommitted_result(
    runtime: &Arc<AppRuntime>,
    outcome: &'static str,
    error_code: &str,
    retry_at: Option<String>,
    account_id: &str,
) -> Result<CredentialUpdateResult, CommandError> {
    let view = list_accounts(runtime)?
        .into_iter()
        .find(|view| view.id == account_id);
    Ok(CredentialUpdateResult {
        outcome,
        error_code: Some(error_code.to_owned()),
        retry_at,
        account: view,
    })
}

#[tauri::command]
pub fn accounts_delete(
    account_id: String,
    app: tauri::AppHandle,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<(), CommandError> {
    let repository = state.repository()?;
    let account = repository
        .account(&account_id)?
        .ok_or_else(|| CommandError::InvalidInput("account not found".to_owned()))?;
    // The account row is the primary record: removing it must not be blocked
    // by a credential-store outage, and no secret value is ever logged here.
    // A failed keyring delete is recorded for startup retry instead of being
    // silently dropped — otherwise the secret would linger in the OS store
    // with nothing left pointing at it.
    if let Some(reference) = account.credential_ref.as_deref()
        && let Err(error) = state.credentials.delete(reference)
        && let Err(record_error) = record_pending_cleanup(
            &repository,
            reference,
            cleanup_error_code(&error),
            unix_seconds(),
        )
    {
        tracing::warn!("could not record pending credential cleanup: {record_error}");
    }
    repository.delete_account(&account_id)?;
    // The bubble would keep drawing the removed account's rings until the
    // next scheduler tick; tell it the account set changed now.
    let _ = app.emit("quota:updated", ());
    Ok(())
}

/// Settings key holding credential deletions that failed and must be retried.
pub const CLEANUP_SETTING_KEY: &str = "credential_cleanup_pending";

/// Stable cleanup-queue code for a candidate credential whose deletion is
/// pending while its probe runs. The entry is written before the probe so an
/// interrupted rotation still reaches the startup sweep; a completed
/// deletion clears it, and a failed one re-records with the real store code.
pub(super) const CANDIDATE_CLEANUP_CODE: &str = "CandidateProbe";

/// One orphaned credential reference waiting for a retry. Only the stable
/// error code is kept — never the secret, and never the store's raw error
/// text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingCredentialCleanup {
    pub credential_ref: String,
    pub error_code: String,
    pub recorded_at: u64,
}

/// Stable, secret-free error code for a failed credential-store operation.
pub(super) fn cleanup_error_code(error: &crate::credentials::CredentialError) -> &'static str {
    match error {
        crate::credentials::CredentialError::EmptyReference => "EmptyReference",
        crate::credentials::CredentialError::StoreUnavailable => "StoreUnavailable",
        crate::credentials::CredentialError::Missing => "Missing",
        crate::credentials::CredentialError::Store(_) => "Store",
    }
}

/// Appends a failed deletion to the persistent queue (deduplicated by
/// reference; a re-record refreshes the stable code and keeps the first
/// timestamp). The queue lives in the settings table, so it survives
/// restarts without a schema change.
pub(crate) fn record_pending_cleanup(
    repository: &LocalRepository,
    credential_ref: &str,
    error_code: &str,
    now: u64,
) -> Result<(), StorageError> {
    let mut queue = load_pending_cleanups(repository)?;
    if let Some(existing) = queue
        .iter_mut()
        .find(|entry| entry.credential_ref == credential_ref)
    {
        error_code.clone_into(&mut existing.error_code);
    } else {
        queue.push(PendingCredentialCleanup {
            credential_ref: credential_ref.to_owned(),
            error_code: error_code.to_owned(),
            recorded_at: now,
        });
    }
    let value = serde_json::to_value(&queue)?;
    repository.set_setting(CLEANUP_SETTING_KEY, &value)
}

/// Removes one queued deletion after its reference was actually deleted.
/// Returns whether an entry was present. A failed persist leaves the entry
/// queued; the sweep treats an already-absent reference as done, so a lost
/// removal cannot wedge the queue shut.
pub(crate) fn remove_pending_cleanup(
    repository: &LocalRepository,
    credential_ref: &str,
) -> Result<bool, StorageError> {
    let mut queue = load_pending_cleanups(repository)?;
    let before = queue.len();
    queue.retain(|entry| entry.credential_ref != credential_ref);
    if queue.len() == before {
        return Ok(false);
    }
    let value = serde_json::to_value(&queue)?;
    repository.set_setting(CLEANUP_SETTING_KEY, &value)?;
    Ok(true)
}

/// Rolls a just-written credential back after its account could not be
/// persisted (the create path's compensation half).
///
/// A successful delete ends the lifecycle. A failed delete is recorded in
/// the persistent cleanup queue when a repository is available, and only
/// logged — with the reference, the failed stage, and a stable error code,
/// never any secret — when it is not. Logging "deleted" here without proof
/// would orphan the secret silently; the queue is what makes the startup
/// sweep able to finish the job.
///
/// The delete operation is injected so tests can exercise every outcome
/// without touching a real OS credential store.
pub(super) fn compensate_credential_failure(
    delete: impl FnOnce(&str) -> Result<(), crate::credentials::CredentialError>,
    repository: Option<&LocalRepository>,
    credential_ref: &str,
    stage: &'static str,
) {
    if let Err(error) = delete(credential_ref) {
        let code = cleanup_error_code(&error);
        match repository {
            Some(repository) => {
                if let Err(record_error) =
                    record_pending_cleanup(repository, credential_ref, code, unix_seconds())
                {
                    tracing::warn!(
                        reference = %credential_ref,
                        stage,
                        code,
                        record_error = %record_error,
                        "credential rollback delete failed and the cleanup queue rejected the entry"
                    );
                }
            }
            None => {
                tracing::warn!(
                    reference = %credential_ref,
                    stage,
                    code,
                    "credential rollback delete failed and no writable storage exists to queue it"
                );
            }
        }
    }
}

pub(super) fn load_pending_cleanups(
    repository: &LocalRepository,
) -> Result<Vec<PendingCredentialCleanup>, StorageError> {
    match repository.get_setting(CLEANUP_SETTING_KEY)? {
        None => Ok(Vec::new()),
        Some(value) => Ok(serde_json::from_value(value)?),
    }
}

/// Retries every queued deletion; entries whose retry succeeds are dropped,
/// the rest stay queued for the next startup. Absence is the goal: a
/// reference that is already gone counts as deleted, whether the deletion
/// happened in a previous pass or the process died after the keyring write
/// completed. The delete operation is injected so tests can exercise every
/// outcome without a real keyring. Returns the number of orphans still
/// pending.
pub(crate) fn retry_pending_cleanups(
    repository: &LocalRepository,
    delete: impl Fn(&str) -> Result<(), crate::credentials::CredentialError>,
) -> Result<usize, StorageError> {
    let queue = load_pending_cleanups(repository)?;
    let mut remaining = Vec::new();
    for entry in queue {
        match delete(&entry.credential_ref) {
            Ok(()) | Err(crate::credentials::CredentialError::Missing) => {}
            Err(_) => remaining.push(entry),
        }
    }
    let still_pending = remaining.len();
    if still_pending == 0 {
        // Clear the key entirely rather than persisting an empty array.
        let empty = serde_json::Value::Array(Vec::new());
        repository.set_setting(CLEANUP_SETTING_KEY, &empty)?;
    } else if let Ok(value) = serde_json::to_value(&remaining) {
        repository.set_setting(CLEANUP_SETTING_KEY, &value)?;
    }
    Ok(still_pending)
}

/// Startup sweep: retries orphaned credential deletions recorded by a
/// previous run. Failures stay queued; the app is unaffected either way.
pub(crate) fn run_credential_cleanup_sweep(state: &AppRuntime) {
    let Ok(repository) = state.repository() else {
        return;
    };
    let credentials = state.credentials.clone();
    match retry_pending_cleanups(&repository, |reference| credentials.delete(reference)) {
        Ok(0) => {}
        Ok(still_pending) => {
            tracing::warn!(still_pending, "credential cleanup entries remain queued");
        }
        Err(error) => tracing::warn!("credential cleanup sweep failed: {error}"),
    }
}

#[tauri::command]
pub async fn accounts_refresh(
    app: AppHandle,
    account_id: Option<String>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Vec<AccountViewModel>, CommandError> {
    refresh_accounts(state.inner(), Some(&app), account_id).await
}

/// Accounts refreshed concurrently per wave. Bounded on purpose: unbounded
/// fan-out would trip provider rate limits, and a quota monitor has nothing
/// to gain from hammering every account at once.
pub(super) const REFRESH_WAVE_SIZE: usize = 4;

/// Refreshes accounts with per-account single-flight and bounded parallelism.
///
/// An account already being refreshed by another entrance (background loop,
/// hotkey, UI) is skipped — the in-flight run's result serves both — and a
/// failing account never blocks its wave-mates. Single-account failures only
/// propagate as an error when that specific account was requested.
pub(crate) async fn refresh_accounts(
    runtime: &Arc<AppRuntime>,
    handle: Option<&AppHandle>,
    account_id: Option<String>,
) -> Result<Vec<AccountViewModel>, CommandError> {
    let refresh_one = account_id.is_some();
    let account_ids: Vec<String> = {
        let repository = runtime.repository()?;
        match account_id {
            Some(id) => vec![id],
            None => repository
                .accounts()?
                .into_iter()
                .map(|account| account.id)
                .collect(),
        }
    };
    refresh_accounts_list(runtime, handle, account_ids, refresh_one).await
}

/// Refreshes an explicit account set. The background loop passes the subset
/// that is actually due; a manual refresh passes the requested account (or
/// every account, for refresh-all). `refresh_one` controls whether a single
/// account's failure propagates to the caller.
pub(crate) async fn refresh_accounts_list(
    runtime: &Arc<AppRuntime>,
    handle: Option<&AppHandle>,
    account_ids: Vec<String>,
    refresh_one: bool,
) -> Result<Vec<AccountViewModel>, CommandError> {
    let mut failed_requested = false;
    let mut single_failure: Option<CommandError> = None;
    for wave in account_ids.chunks(REFRESH_WAVE_SIZE) {
        let mut tasks = Vec::with_capacity(wave.len());
        for account_id in wave {
            let runtime = Arc::clone(runtime);
            let account_id = account_id.to_owned();
            let handle = handle.cloned();
            tasks.push(tauri::async_runtime::spawn(async move {
                // The lease owns the slot from acquisition to the end of the
                // task — success, error, or panic all release it on drop.
                let Some(_lease) = RefreshLease::acquire(&runtime.refresh_gate, &account_id) else {
                    // Merged into an in-flight refresh; its outcome applies.
                    return Ok(account_id);
                };
                let started_at = unix_seconds();
                let outcome: Result<(), CommandError> = async {
                    let repository = runtime.repository()?;
                    refresh_account(
                        repository,
                        &runtime.adapter,
                        &runtime.anthropic,
                        &runtime.google,
                        &runtime.credentials,
                        &account_id,
                        started_at,
                    )
                    .await
                    .map_err(|error| match error {
                        crate::scheduler::RefreshError::Provider(provider) => {
                            CommandError::Provider(provider)
                        }
                        crate::scheduler::RefreshError::Storage(storage) => {
                            CommandError::Storage(storage)
                        }
                    })?;
                    Ok(())
                }
                .await;
                // Notifications are best-effort and never change the outcome.
                if let Some(handle) = handle.as_ref() {
                    notify_account_events(runtime.as_ref(), handle, &account_id);
                }
                // The lease releases the gate when it drops at task end —
                // no explicit release to forget on a new early-return path.
                let failed_id = account_id.clone();
                outcome.map(|()| account_id).map_err(|error| {
                    // The stable code drives the log line; the full error
                    // travels too so a single-account request can surface it.
                    // Display strings are built from kinds, statuses, and
                    // constants — provider response bodies never enter them.
                    let code = match &error {
                        CommandError::Provider(provider) => provider.code.name().to_owned(),
                        CommandError::Storage(_) => "Storage".to_owned(),
                        _ => "CommandFailed".to_owned(),
                    };
                    (failed_id, code, error)
                })
            }));
        }
        for task in tasks {
            match task.await {
                Ok(Ok(_)) => {}
                Ok(Err((account_id, code, error))) => {
                    tracing::warn!(account = %account_id, code = %code, "refresh failed");
                    failed_requested |= refresh_one;
                    // A single-account request surfaces the original failure
                    // so its stable code reaches the webview (the expired-key
                    // branch keys on it); multi-account waves only report
                    // through the snapshot event.
                    if refresh_one {
                        single_failure = Some(error);
                    }
                }
                Err(join_error) => {
                    tracing::warn!("refresh task joined with error: {join_error}");
                    failed_requested |= refresh_one;
                }
            }
        }
    }
    if refresh_one && failed_requested {
        return Err(single_failure.unwrap_or_else(|| {
            CommandError::InvalidInput("failed to refresh account".to_owned())
        }));
    }
    // The bubble is a separate webview and never sees this command's return
    // value; error snapshots and account changes reach it only through this
    // event, so it must fire on the manual and first-refresh paths too — not
    // just on the scheduler and hotkey callers that emit on their own.
    if let Some(handle) = handle {
        let _ = handle.emit("quota:updated", ());
    }
    list_accounts(runtime)
}

/// Setup profiles for the built-in providers, straight from their embedded
/// manifests: base URL, capability level, and the endpoints each provider
/// actually declares. Community packs from the data directory are appended.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestProfilesView {
    pub profiles: Vec<crate::providers::builtin::ManifestProfile>,
    /// Community packs that failed validation, as "file: reason" strings.
    pub skipped: Vec<String>,
    /// Valid community packs with their source file and the most recent
    /// request status across accounts using them.
    pub community: Vec<CommunityPackView>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityPackView {
    pub id: String,
    pub name: String,
    pub file: Option<String>,
    pub schema_version: u32,
    pub auth_methods: Vec<String>,
    pub account_count: usize,
    /// Latest attempt across accounts of this pack, when any exists.
    pub last_attempt_at: Option<u64>,
    /// `idle` | `refreshing` | `healthy` | `failed`, from the same account.
    pub last_status: Option<String>,
    pub last_error_code: Option<String>,
}

fn community_pack_views(
    repository: &LocalRepository,
    packs: &[crate::providers::community::CommunityManifest],
) -> Vec<CommunityPackView> {
    let accounts = repository.accounts().unwrap_or_default();
    packs
        .iter()
        .map(|pack| {
            let matching: Vec<_> = accounts
                .iter()
                .filter(|account| {
                    account.provider_id.split(':').next() == Some(pack.manifest.id.as_str())
                })
                .collect();
            let mut latest: Option<(u64, String, Option<String>)> = None;
            for account in &matching {
                let state = repository.refresh_state(&account.id).unwrap_or_default();
                let attempt = state.last_started_at.unwrap_or(0);
                if latest
                    .as_ref()
                    .is_none_or(|(previous, _, _)| attempt >= *previous)
                {
                    let status = match state.status {
                        RefreshStatus::Idle => "idle",
                        RefreshStatus::Refreshing => "refreshing",
                        RefreshStatus::Succeeded => "healthy",
                        RefreshStatus::Failed => "failed",
                    };
                    latest = Some((attempt, status.to_owned(), state.error_code.clone()));
                }
            }
            CommunityPackView {
                id: pack.manifest.id.clone(),
                name: pack.manifest.name.clone(),
                file: pack
                    .source_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
                schema_version: pack.manifest.schema_version,
                auth_methods: pack.manifest.auth.clone(),
                account_count: matching.len(),
                last_attempt_at: latest.as_ref().map(|(attempt, _, _)| *attempt),
                last_status: latest.as_ref().map(|(_, status, _)| status.clone()),
                last_error_code: latest.and_then(|(_, _, error)| error),
            }
        })
        .collect()
}

#[tauri::command]
pub fn manifest_profiles(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<ManifestProfilesView, CommandError> {
    let mut profiles = crate::providers::builtin::manifest_profiles();
    let directory = crate::providers::builtin::community_manifest_dir(&state.data_dir);
    let scan = crate::providers::community::scan_community_manifests(&directory);
    let skipped = scan.skipped;
    let packs = crate::providers::community::dedupe_community(scan.loaded);
    for pack in &packs {
        let file_name = pack
            .source_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        profiles.push(crate::providers::builtin::profile_from_manifest(
            pack.manifest.clone(),
            "community",
            file_name,
        ));
    }
    let community_packs = community_pack_views(&state.repository()?, &packs);
    Ok(ManifestProfilesView {
        profiles,
        skipped,
        community: community_packs,
    })
}

/// The `docs/09` provider capability catalog: every planned provider with its
/// account types, units, and windows; implemented providers carry their
/// capability level from the embedded manifest.
#[tauri::command]
pub fn provider_matrix() -> Result<Vec<crate::providers::builtin::ProviderMatrixRow>, CommandError>
{
    Ok(crate::providers::builtin::provider_matrix())
}

#[cfg(test)]
mod cadence_tests {
    use super::*;

    fn runtime_with_intervals(intervals: &[u64]) -> (AppRuntime, PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-cadence-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        for (index, secs) in intervals.iter().enumerate() {
            let mut config = OpenAiCompatibleConfig::new(
                format!("cadence-{index}"),
                "Cadence",
                "https://cadence.test/v1",
            );
            config.default_refresh = std::time::Duration::from_secs(*secs);
            repository.upsert_provider(&config, 1).expect("provider");
        }
        (runtime, path)
    }

    /// A panic elsewhere while a refresh held the gate must not turn every
    /// later refresh into a second panic; the set has no broken invariant.
    #[test]
    fn a_poisoned_refresh_gate_still_acquires_and_releases() {
        let gate = InFlightGate::default();
        let held = std::sync::Arc::clone(&gate.held);
        let _ = std::thread::spawn(move || {
            let _guard = held.lock().expect("lock for poisoning");
            panic!("poison the refresh gate");
        })
        .join();

        assert!(gate.try_acquire("account-1"), "acquire must recover");
        gate.release("account-1");
        assert!(
            gate.try_acquire("account-1"),
            "release must have cleared the slot"
        );
        gate.release("account-1");
    }

    #[test]
    fn background_interval_follows_the_fastest_declared_provider() {
        let (runtime, path) = runtime_with_intervals(&[300, 120]);
        assert_eq!(
            runtime.background_refresh_interval(),
            std::time::Duration::from_secs(120)
        );
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn background_interval_is_floored_and_never_exceeds_the_global_cadence() {
        // A 10-second declaration must not hammer an API; a 1-hour one must
        // not make the dashboard staler than the global cadence.
        let (runtime, path) = runtime_with_intervals(&[10, 3_600]);
        let interval = runtime.background_refresh_interval();
        assert!(interval >= std::time::Duration::from_secs(60));
        assert!(interval <= runtime.freshness_policy.refresh_cadence());
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn background_interval_falls_back_without_declared_intervals() {
        // All manifests declare the 300 s default, so the honest no-provider
        // fallback is the freshness cadence itself.
        let (runtime, path) = runtime_with_intervals(&[]);
        assert_eq!(
            runtime.background_refresh_interval(),
            runtime.freshness_policy.refresh_cadence()
        );
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }

    fn runtime_with_account() -> (AppRuntime, PathBuf, String) {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-plan-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        let account_id = "account-cadence".to_owned();
        let mut config = OpenAiCompatibleConfig::new(
            format!("cadence-0:{account_id}"),
            "Cadence",
            "https://cadence.test/v1",
        );
        config.default_refresh = std::time::Duration::from_secs(300);
        repository.upsert_provider(&config, 1).expect("provider");
        let account = AccountMetadata::from_auth_input(
            account_id.clone(),
            format!("cadence-0:{account_id}"),
            "Cadence work",
            "api_key",
            None,
            HashMap::new(),
            true,
            None,
        );
        repository.upsert_account(&account, 1).expect("account");
        (runtime, path, account_id)
    }

    #[test]
    fn background_plan_refreshes_never_refreshed_and_then_waits() {
        let (runtime, path, account_id) = runtime_with_account();
        let now = 1_800_000_000u64;
        let plan = runtime.background_plan(now).expect("plan");
        assert_eq!(plan.due, vec![account_id.clone()]);
        assert_eq!(plan.sleep, std::time::Duration::from_secs(30));

        let repository = runtime.repository().expect("database");
        repository
            .mark_refresh_succeeded(&account_id, now)
            .expect("success");
        let plan = runtime.background_plan(now).expect("plan");
        assert!(plan.due.is_empty(), "a just-refreshed account waits");
        assert!(plan.sleep >= std::time::Duration::from_secs(30));
        assert!(plan.sleep <= runtime.refresh_cadence());
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn background_plan_respects_failure_backoff() {
        let (runtime, path, account_id) = runtime_with_account();
        let now = 1_800_000_000u64;
        let repository = runtime.repository().expect("database");
        repository
            .mark_refresh_failed(
                &account_id,
                now,
                "RateLimited",
                Some(now + 600),
                Some(429),
                Some("quota".to_owned()),
            )
            .expect("failure");
        let plan = runtime.background_plan(now).expect("plan");
        assert!(plan.due.is_empty(), "the backoff window is still open");
        assert_eq!(plan.sleep, std::time::Duration::from_secs(600));
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn adaptive_mode_extends_idle_accounts_and_shortens_low_quota() {
        let (runtime, path, account_id) = runtime_with_account();
        let now = 1_800_000_000u64;
        let repository = runtime.repository().expect("database");
        repository
            .set_setting(
                super::super::refresh::ADAPTIVE_REFRESH_KEY,
                &serde_json::Value::Bool(true),
            )
            .expect("adaptive setting");
        let provider_id = "cadence-0:account-cadence";
        assert_eq!(
            runtime.account_interval(&repository, &account_id, provider_id, now),
            std::time::Duration::from_secs(600),
            "no activity doubles the 300 s provider default, under the 30 min ceiling"
        );

        // Two token snapshots one minute apart, with 5% remaining: activity
        // plus a nearly empty quota halves the interval.
        let snapshot = |used: f64, remaining: f64| {
            crate::domain::provider::QuotaSnapshotSet::new(vec![
                crate::domain::provider::QuotaSnapshot {
                    account_id: Some(account_id.clone()),
                    metric_id: Some("tokens".to_owned()),
                    unit: Some(QuotaUnit::Token),
                    used: Some(used),
                    limit: Some(1_000.0),
                    remaining: Some(remaining),
                    status: SnapshotStatus::Available,
                    ..crate::domain::provider::QuotaSnapshot::default()
                },
            ])
        };
        repository
            .upsert_snapshot_set(&account_id, &snapshot(100.0, 900.0), now - 120)
            .expect("first snapshot");
        repository
            .upsert_snapshot_set(&account_id, &snapshot(160.0, 50.0), now - 60)
            .expect("second snapshot");
        assert_eq!(
            runtime.account_interval(&repository, &account_id, provider_id, now),
            std::time::Duration::from_secs(150)
        );
        drop(runtime);
        let _ = std::fs::remove_file(&path);
    }
}

pub(super) fn list_accounts(state: &AppRuntime) -> Result<Vec<AccountViewModel>, CommandError> {
    let repository = state.repository()?;
    let now = unix_seconds();
    let accounts = repository.accounts()?;
    let mut views = Vec::with_capacity(accounts.len());
    for account in &accounts {
        if let Some(view) = repository.account_view(&account.id, now, state.freshness_policy)? {
            let mut model = account_view_to_model(view);
            model.diagnostics.next_scheduled_at =
                state.next_refresh_at(&repository, &account.id, &account.provider_id, now);
            views.push(model);
        }
    }
    Ok(views)
}

/// Validated relative endpoints for a new account. The default `/usage`
/// endpoint only applies when nothing else is configured, so accounts that
/// declare only a balance endpoint are not probed at a path that may not exist.
#[derive(Debug)]
pub(super) struct AccountEndpoints {
    pub(super) models: Option<String>,
    pub(super) quota: Option<String>,
    pub(super) usage: Option<String>,
    pub(super) balance: Option<String>,
    /// A declared reset endpoint is a real request target, not documentation:
    /// dropping it here made manifest-declared resets unreachable.
    pub(super) reset: Option<String>,
}

/// Everything account persistence needs, resolved from either the generic
/// OpenAI-compatible path or a built-in provider manifest.
#[derive(Debug)]
pub(super) struct ResolvedNewAccount {
    /// Brand prefix for the per-account provider id (`deepseek:account-…`).
    pub(super) provider_prefix: String,
    pub(super) display_name: String,
    pub(super) base_url: String,
    pub(super) endpoints: AccountEndpoints,
    /// The credential header the resolved wire format authenticates with.
    pub(super) api_key_header: &'static str,
    /// Wire protocol the account speaks in the config vocabulary
    /// (`anthropic` / `google-ai`); `None` means OpenAI-compatible. Persisted
    /// on the config so refresh routing never re-derives it from the id.
    pub(super) api_format: Option<String>,
}

/// Normalizes a creation-time wire format onto the config vocabulary: native
/// formats keep their canonical spelling, and the OpenAI-compatible default
/// (plus anything unrecognized) stores as `None`.
pub(super) fn config_api_format(api_format: &str) -> Option<String> {
    match crate::domain::provider::WireFormat::parse(api_format) {
        Some(crate::domain::provider::WireFormat::OpenAiCompatible) | None => None,
        Some(format) => Some(format.as_str().to_owned()),
    }
}

/// The credential header each supported wire format authenticates with.
/// Unrecognized formats ride the OpenAI-compatible transport and its
/// `Authorization` header.
pub(super) fn api_key_header_for_format(api_format: &str) -> &'static str {
    crate::domain::provider::WireFormat::parse(api_format).map_or(
        "Authorization",
        crate::domain::provider::WireFormat::api_key_header,
    )
}

pub(super) fn resolve_new_account(
    input: &GenericOpenAiAccountInput,
    data_dir: Option<&std::path::Path>,
) -> Result<ResolvedNewAccount, CommandError> {
    let label = input.label.trim().to_owned();
    if label.is_empty() {
        return Err(CommandError::InvalidInput(
            "account label is required".to_owned(),
        ));
    }
    if label.chars().count() > MAX_ACCOUNT_LABEL_CHARS {
        return Err(CommandError::InvalidInput(format!(
            "account label must be at most {MAX_ACCOUNT_LABEL_CHARS} characters"
        )));
    }
    if input.api_key.trim().is_empty() {
        return Err(CommandError::InvalidInput("API key is required".to_owned()));
    }

    if input.provider_id == "generic.openai_compatible" {
        let base_url = validate_user_base_url(&input.base_url)?;
        let api_format = input.api_format.as_deref().unwrap_or("openai_compatible");
        return match api_format {
            // The probing format: optional user-named quota/usage/balance
            // endpoints are honored alongside the default quota probe.
            "openai_compatible" => {
                let usage = input
                    .usage_endpoint
                    .as_deref()
                    .map(normalize_endpoint)
                    .transpose()?;
                let balance = input
                    .balance_endpoint
                    .as_deref()
                    .map(normalize_endpoint)
                    .transpose()?;
                let quota = match input.quota_endpoint.as_deref() {
                    Some(path) => Some(normalize_endpoint(path)?),
                    None if usage.is_none() && balance.is_none() => {
                        Some(normalize_endpoint(DEFAULT_QUOTA_ENDPOINT)?)
                    }
                    None => None,
                };
                Ok(ResolvedNewAccount {
                    provider_prefix: "generic.openai_compatible".to_owned(),
                    display_name: "OpenAI-compatible".to_owned(),
                    base_url,
                    endpoints: AccountEndpoints {
                        models: None,
                        quota,
                        usage,
                        balance,
                        reset: None,
                    },
                    api_key_header: api_key_header_for_format(api_format),
                    api_format: None,
                })
            }
            // The native wire formats dispatch to their own adapters by the
            // config's `api_format` field. Their capability is the adapter's
            // own (L2: key probe plus any rate-limit headers the gateway
            // returns), so user-supplied probe endpoints are not applicable
            // and are deliberately ignored.
            "anthropic" | "gemini" => Ok(ResolvedNewAccount {
                provider_prefix: api_format.to_owned(),
                display_name: if api_format == "anthropic" {
                    "Anthropic-compatible".to_owned()
                } else {
                    "Gemini-compatible".to_owned()
                },
                base_url,
                endpoints: AccountEndpoints {
                    models: None,
                    quota: None,
                    usage: None,
                    balance: None,
                    reset: None,
                },
                api_key_header: api_key_header_for_format(api_format),
                api_format: config_api_format(api_format),
            }),
            other => Err(CommandError::InvalidInput(format!(
                "unsupported API format `{other}` (openai_compatible, anthropic, gemini)"
            ))),
        };
    }

    // A built-in provider: the embedded manifest is authoritative for the
    // base URL and endpoints — client-supplied paths are ignored, so the
    // capability matrix actually gates what gets probed.
    let (profiles, _) = crate::providers::builtin::all_manifest_profiles(data_dir);
    let profile = profiles
        .into_iter()
        .find(|profile| profile.id == input.provider_id)
        .ok_or_else(|| CommandError::InvalidInput("unsupported provider id".to_owned()))?;
    // A gateway (`customBaseUrl`) has no fixed host — its manifest carries a
    // placeholder like `https://your-gateway.example`, so the account form's
    // URL is the only real host and must be used.
    let base_url = if profile.custom_base_url {
        validate_user_base_url(&input.base_url)?
    } else {
        profile.base_url
    };
    Ok(ResolvedNewAccount {
        provider_prefix: profile.id,
        display_name: profile.name,
        base_url,
        endpoints: AccountEndpoints {
            models: profile.endpoints.models,
            quota: profile.endpoints.quota,
            usage: profile.endpoints.usage,
            balance: profile.endpoints.balance,
            reset: profile.endpoints.reset,
        },
        api_key_header: api_key_header_for_format(&profile.api_format),
        api_format: config_api_format(&profile.api_format),
    })
}

/// Validates a base URL the user typed (custom provider or gateway profile).
///
/// Absolute http(s) with a host. Credentials embedded in the URL are rejected
/// because the base URL is persisted to `SQLite`, which must never hold secrets.
pub(super) fn validate_user_base_url(base_url: &str) -> Result<String, CommandError> {
    let trimmed = base_url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CommandError::InvalidInput("base URL must be an absolute http or https URL".to_owned())
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CommandError::InvalidInput(
            "base URL must use http or https".to_owned(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CommandError::InvalidInput(
            "base URL must include a host".to_owned(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CommandError::InvalidInput(
            "base URL must not embed credentials".to_owned(),
        ));
    }
    // The base URL is persisted and shown in logs and error paths; a query or
    // fragment could carry a token into all of them. Endpoint paths belong in
    // their own form fields.
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CommandError::InvalidInput(
            "base URL must not include a query or fragment".to_owned(),
        ));
    }
    // Plaintext HTTP exposes the API key to everyone on the path. It stays
    // available for loopback development proxies only; remote and LAN hosts
    // must use https.
    if parsed.scheme() == "http" && !is_loopback_host(parsed.host_str().unwrap_or_default()) {
        return Err(CommandError::InvalidInput(
            "plaintext http is only allowed for localhost; use https for this host".to_owned(),
        ));
    }
    // The gateway form prefills the manifest placeholder, so an unedited
    // submit would otherwise persist a host that can never resolve and fail
    // every refresh silently. `.example`/`.invalid` are IANA-reserved
    // (RFC 2606) and never resolve; `.test` and `localhost` are left alone
    // because local gateways legitimately use them.
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "example"
        || host.ends_with(".example")
        || host == "invalid"
        || host.ends_with(".invalid")
    {
        return Err(CommandError::InvalidInput(format!(
            "base URL host `{host}` is a reserved placeholder that can never resolve; enter your own host"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Unpredictable, collision-free account identifier.
///
/// The wall clock is not a uniqueness source: two concurrent creates inside
/// the same millisecond used to produce identical ids — and therefore
/// identical provider ids and credential references, racing each other in
/// the keyring and the database. A nanoid gives every creation its own
/// namespace without depending on timing.
pub(super) fn generate_account_id() -> String {
    format!("account-{}", nanoid::nanoid!(12))
}

/// The three names a new account registers under — the account id and the
/// provider id and credential reference derived from it, so they cannot
/// drift apart.
pub(super) fn new_account_identity(provider_prefix: &str) -> (String, String, String) {
    let account_id = generate_account_id();
    let provider_id = format!("{provider_prefix}:{account_id}");
    let credential_ref = format!("account/{account_id}");
    (account_id, provider_id, credential_ref)
}

pub(super) fn persist_new_account(
    state: &AppRuntime,
    label: &str,
    resolved: &ResolvedNewAccount,
    api_key: &str,
    lan_approved: bool,
) -> Result<AccountMetadata, CommandError> {
    let (account_id, provider_id, credential_ref) = new_account_identity(&resolved.provider_prefix);
    let mut config = OpenAiCompatibleConfig::new(
        provider_id,
        resolved.display_name.clone(),
        resolved.base_url.clone(),
    );
    config.allow_private_network = Some(lan_approved);
    config.credential_ref = Some(credential_ref.clone());
    resolved
        .api_key_header
        .clone_into(&mut config.api_key_header);
    config.api_format.clone_from(&resolved.api_format);
    config
        .models_endpoint
        .clone_from(&resolved.endpoints.models);
    config.quota_endpoint.clone_from(&resolved.endpoints.quota);
    config.usage_endpoint.clone_from(&resolved.endpoints.usage);
    config
        .balance_endpoint
        .clone_from(&resolved.endpoints.balance);
    config.reset_endpoint.clone_from(&resolved.endpoints.reset);
    config.auth_method = AuthMethod::ApiKey;
    config.validate()?;
    state.credentials.set(&credential_ref, api_key)?;
    // From here on the secret exists in the OS store, so every failure path
    // must attempt a rollback and, when the rollback itself fails, leave a
    // durable trace the startup sweep can act on.
    let rollback = |reference: &str| state.credentials.delete(reference);
    let repository = match state.repository() {
        Ok(repository) => repository,
        Err(error) => {
            // Without a database there is nowhere to queue a failed delete;
            // the limitation is logged, not claimed as cleaned.
            compensate_credential_failure(rollback, None, &credential_ref, "repository_open");
            return Err(error);
        }
    };
    if let Err(error) = repository.upsert_provider(&config, unix_seconds()) {
        compensate_credential_failure(
            rollback,
            Some(&repository),
            &credential_ref,
            "provider_upsert",
        );
        return Err(CommandError::Storage(error));
    }
    let account = AccountMetadata::from_auth_input(
        account_id,
        config.id.clone(),
        label.to_owned(),
        "api_key",
        Some(credential_ref.clone()),
        HashMap::new(),
        true,
        None,
    );
    if let Err(error) = repository.upsert_account(&account, unix_seconds()) {
        compensate_credential_failure(
            rollback,
            Some(&repository),
            &credential_ref,
            "account_upsert",
        );
        return Err(CommandError::Storage(error));
    }
    Ok(account)
}

pub(super) async fn create_account(
    state: &AppRuntime,
    input: GenericOpenAiAccountInput,
) -> Result<AccountViewModel, CommandError> {
    let resolved = resolve_new_account(&input, Some(&state.data_dir))?;
    // The consent gate runs on the validated target the account will really
    // use — never on a frontend-supplied boolean. Targets the user has
    // explicitly trusted skip the per-creation prompt; the trust list is
    // revocable in the settings page and the one-time token stays the only
    // path for everything unlisted. Classification can hit DNS, so keep the
    // blocking work off the async runtime's workers instead of stalling other
    // IPC commands.
    let trusted = load_lan_trusts(&state.repository()?)?;
    let ledger = state.lan_consents.clone();
    let target = resolved.base_url.clone();
    let token = input.lan_consent_token.clone();
    let lan_approved = tauri::async_runtime::spawn_blocking(move || {
        authorize_lan_target(&ledger, &trusted, &target, token.as_deref())
    })
    .await
    .map_err(|error| CommandError::InvalidInput(format!("LAN classification failed: {error}")))??;
    let label = input.label.trim().to_owned();
    let account = persist_new_account(state, &label, &resolved, &input.api_key, lan_approved)?;
    let view = state
        .repository()?
        .account_view(&account.id, unix_seconds(), state.freshness_policy)?
        .ok_or_else(|| {
            CommandError::InvalidInput("created account could not be read".to_owned())
        })?;
    Ok(account_view_to_model(view))
}

/// Writes a replacement secret under an account's existing credential
/// reference, keeping the account, provider row and history untouched.
///
/// The setter is injected so tests can exercise the guard rails without a
/// real OS credential store.
pub(super) fn update_credential_in(
    repository: &LocalRepository,
    set_secret: impl FnOnce(&str, &str) -> Result<(), crate::credentials::CredentialError>,
    account_id: &str,
    api_key: &str,
) -> Result<(), CommandError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(CommandError::InvalidInput(
            "api key must not be empty".to_owned(),
        ));
    }
    let account = repository
        .account(account_id)?
        .ok_or_else(|| CommandError::InvalidInput("account not found".to_owned()))?;
    let reference = account.credential_ref.ok_or_else(|| {
        CommandError::InvalidInput("account does not store a keyring credential".to_owned())
    })?;
    set_secret(&reference, key).map_err(CommandError::from)
}

pub(super) fn update_credential(
    state: &AppRuntime,
    account_id: &str,
    api_key: &str,
) -> Result<(), CommandError> {
    let repository = state.repository()?;
    let credentials = state.credentials.clone();
    update_credential_in(
        &repository,
        |reference, secret| credentials.set(reference, secret),
        account_id,
        api_key,
    )
}

pub(super) fn normalize_endpoint(value: &str) -> Result<String, CommandError> {
    let value = value.trim();
    if value.is_empty()
        || !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
    {
        return Err(CommandError::InvalidInput(
            "quota endpoint must be a relative path such as /usage".to_owned(),
        ));
    }
    Ok(value.to_owned())
}

/// Worst PRD health grade across the account's usable quota values. Only
/// snapshots the parser trusted (`Available`/`Partial`) can drive a severity;
/// unknown or failed metrics stay unmeasurable instead of implying an empty
/// quota. Last known values count regardless of snapshot age — freshness is
/// surfaced separately in the UI.
pub(super) fn account_data_grade(snapshots: &[SnapshotViewDto]) -> Option<HealthGrade> {
    // A negative balance is a hard failure even when the provider reports no
    // limit to form a ratio: the account cannot pay for the next request.
    // DeepSeek reports exactly this shape (`total_balance: "-0.23"` with
    // `is_available: false`), and calling it healthy would hide the problem.
    if snapshots.iter().any(|view| {
        matches!(
            view.snapshot.status,
            SnapshotStatus::Available | SnapshotStatus::Partial
        ) && view
            .snapshot
            .remaining
            .is_some_and(|remaining| remaining < 0.0)
    }) {
        return Some(HealthGrade::Critical);
    }
    worst_grade(snapshots.iter().map(|view| match view.snapshot.status {
        SnapshotStatus::Available | SnapshotStatus::Partial => remaining_ratio(
            view.snapshot.remaining,
            view.snapshot.used,
            view.snapshot.limit,
        ),
        _ => None,
    }))
}

pub(super) fn account_view_to_model(view: AccountViewDto) -> AccountViewModel {
    let provider_name = view.provider.as_ref().map_or_else(
        || view.account.provider_id.clone(),
        |provider| provider.display_name.clone(),
    );
    let snapshots = view
        .snapshots
        .iter()
        .map(snapshot_to_model)
        .collect::<Vec<_>>();
    let freshness = snapshots
        .iter()
        .map(|snapshot| snapshot.freshness.as_str())
        .max_by_key(|value| match *value {
            "fresh" => 0,
            "stale" => 1,
            "expired" => 2,
            _ => 3,
        })
        .unwrap_or("unknown")
        .to_owned();
    let error_code = view.refresh.error_code.clone();
    let has_error = view.refresh.status == RefreshStatus::Failed;
    // Error and unavailable describe connection/data reliability and win over
    // value-driven grades; a critical/attention ratio outranks plain staleness
    // because the stale state stays visible through freshness and notices.
    let status = if has_error {
        "error"
    } else if snapshots.is_empty() {
        "unavailable"
    } else {
        match account_data_grade(&view.snapshots) {
            Some(HealthGrade::Critical) => "critical",
            Some(HealthGrade::Attention) => "attention",
            _ if freshness == "stale" => "stale",
            _ => "healthy",
        }
    };
    let source = snapshots.first().map(|snapshot| snapshot.source.clone());
    let last_updated_at = view
        .snapshots
        .iter()
        .map(|snapshot| snapshot.observed_at)
        .max();
    AccountViewModel {
        id: view.account.id,
        capability_level: crate::providers::builtin::builtin_capability_level(
            &view.account.provider_id,
        ),
        diagnostics: RefreshDiagnosticsViewModel::from_state(&view.refresh),
        provider_id: view.account.provider_id,
        provider_name,
        label: view.account.label,
        account_type: view.account.account_type,
        status: status.to_owned(),
        freshness,
        snapshots,
        source,
        last_updated_at,
        error_code,
        error_message: has_error
            .then(|| "Refresh failed. Last known values are retained.".to_owned()),
    }
}

pub(super) fn snapshot_to_model(view: &SnapshotViewDto) -> QuotaViewModel {
    let snapshot = &view.snapshot;
    QuotaViewModel {
        id: snapshot
            .id
            .clone()
            .or_else(|| snapshot.metric_id.clone())
            .unwrap_or_else(|| format!("metric-{}", view.observed_at)),
        metric_name: snapshot
            .metric_name
            .clone()
            .or_else(|| snapshot.metric_id.clone())
            .unwrap_or_else(|| "Quota".to_owned()),
        unit: quota_unit(snapshot.unit.as_ref()),
        currency: snapshot.currency.clone(),
        used: snapshot.used,
        limit: snapshot.limit,
        remaining: snapshot.remaining,
        window: snapshot.window.as_ref().map(|window| QuotaWindowViewModel {
            window_type: window
                .window_type
                .map(|value| format!("{value:?}").to_lowercase()),
            starts_at: window.starts_at.clone(),
            ends_at: window.ends_at.clone(),
            reset_at: window
                .reset_at
                .clone()
                .or_else(|| snapshot.reset_at.clone()),
        }),
        observed_at: view.observed_at,
        source: source_name(snapshot.source),
        freshness: freshness_name(view.freshness),
        status: snapshot_status(snapshot.status),
    }
}

pub(super) fn quota_unit(unit: Option<&QuotaUnit>) -> String {
    unit.map_or_else(
        || "unknown".to_owned(),
        |value| format!("{value:?}").to_lowercase(),
    )
}

pub(super) fn source_name(source: DataSource) -> String {
    match source {
        DataSource::OfficialApi => "OFFICIAL_API",
        DataSource::OAuthApi => "OAUTH_API",
        DataSource::BrowserSession => "BROWSER_SESSION",
        DataSource::Cookie => "COOKIE",
        DataSource::CliLocal => "CLI_LOCAL",
        DataSource::LocalDb => "LOCAL_DB",
        DataSource::CustomEndpoint => "CUSTOM_ENDPOINT",
        DataSource::Manual => "MANUAL",
        DataSource::Cached => "CACHED",
    }
    .to_owned()
}

pub(super) fn freshness_name(freshness: Freshness) -> String {
    format!("{freshness:?}").to_lowercase()
}

pub(super) fn snapshot_status(status: SnapshotStatus) -> String {
    format!("{status:?}").to_lowercase()
}
