// Anthropic native-protocol adapter
//! Anthropic Messages-API adapter (L2: Health/Model).
//!
//! Anthropic does not publish an account-quota endpoint for API keys, so this
//! adapter reports exactly what the official surface provides and nothing
//! more: `GET /v1/models` doubles as a health and account-identity probe
//! (401 → auth problem, 200 → healthy), and the documented
//! `anthropic-ratelimit-*` response headers become quota-shaped snapshots
//! when present. It never invents a usage or balance endpoint to fill a UI
//! progress bar (docs/09: unknown is not zero).

use crate::credentials::{CredentialError, CredentialStore};
use crate::domain::provider::{
    AccountContext, AccountIdentity, Confidence, FetchContext, HealthStatus,
    OpenAiCompatibleConfig, ProviderAdapter, ProviderDescriptor, ProviderError, ProviderErrorKind,
    ProviderResult, QuotaSnapshot, QuotaSnapshotSet, QuotaUnit, SnapshotStatus, UsagePoint,
    UsageRange, WindowType,
};
use crate::networking::{HttpClient, HttpClientConfig, ProxyState};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_MAX_RESPONSE_BYTES: usize = 512 * 1024;
/// The API version header Anthropic documents for every REST call.
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Rate-limit response headers per the official rate-limits documentation:
/// `anthropic-ratelimit-unified-5h-*` / `...-7d-*` carry the platform's 5 h
/// rolling and weekly windows; `anthropic-ratelimit-tokens-*` reports whichever
/// token limit is currently most restrictive and `anthropic-ratelimit-requests-*`
/// the request-per-minute window. Each entry: (prefix, tag, known span in
/// seconds, unit). A zero span means the window identity is unknown — the
/// snapshot then carries only the reset instant, never an invented span.
const RATE_LIMIT_PREFIXES: [(&str, &str, i64, QuotaUnit); 4] = [
    (
        "anthropic-ratelimit-unified-5h",
        "5h",
        5 * 3600,
        QuotaUnit::Token,
    ),
    (
        "anthropic-ratelimit-unified-7d",
        "7d",
        7 * 86_400,
        QuotaUnit::Token,
    ),
    ("anthropic-ratelimit-tokens", "tokens", 0, QuotaUnit::Token),
    (
        "anthropic-ratelimit-requests",
        "requests",
        0,
        QuotaUnit::Request,
    ),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdapterLimits {
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

impl Default for AdapterLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AnthropicAdapter {
    client: HttpClient,
    config: OpenAiCompatibleConfig,
}

impl AnthropicAdapter {
    pub fn new(limits: AdapterLimits, config: OpenAiCompatibleConfig) -> ProviderResult<Self> {
        Self::new_with_proxy(limits, config, None)
    }

    /// [`Self::new`] routed through an explicit user-configured proxy.
    pub fn new_with_proxy(
        limits: AdapterLimits,
        config: OpenAiCompatibleConfig,
        proxy: Option<String>,
    ) -> ProviderResult<Self> {
        if limits.timeout.is_zero() || limits.max_response_bytes == 0 {
            return Err(ProviderError::new(
                ProviderErrorKind::ConfigInvalid,
                "HTTP timeout and response limit must be positive",
            ));
        }
        // Shared transport authority: redirects denied, no implicit proxy,
        // streaming size cap. Only timeout, cap size and the user's own
        // explicit proxy vary per adapter.
        let client = HttpClient::new(HttpClientConfig::from_adapter_limits_with_proxy(
            limits.timeout,
            limits.max_response_bytes,
            proxy,
        ))?;
        Ok(Self { client, config })
    }

    pub fn with_default_limits(config: OpenAiCompatibleConfig) -> ProviderResult<Self> {
        Self::new(AdapterLimits::default(), config)
    }

    pub fn with_proxy(
        proxy: Option<String>,
        config: OpenAiCompatibleConfig,
    ) -> ProviderResult<Self> {
        Self::new_with_proxy(AdapterLimits::default(), config, proxy)
    }

    /// [`Self::new`] sharing the application's live proxy policy: route
    /// selection (direct / system / custom) is read per request, so a
    /// settings change applies without rebuilding the adapter.
    pub fn with_shared_proxy(
        config: OpenAiCompatibleConfig,
        state: Arc<ProxyState>,
    ) -> ProviderResult<Self> {
        let limits = AdapterLimits::default();
        if limits.timeout.is_zero() || limits.max_response_bytes == 0 {
            return Err(ProviderError::new(
                ProviderErrorKind::ConfigInvalid,
                "HTTP timeout and response limit must be positive",
            ));
        }
        let client = HttpClient::with_state(
            HttpClientConfig::from_adapter_limits(limits.timeout, limits.max_response_bytes),
            Some(state),
        )?;
        Ok(Self { client, config })
    }

    pub fn config(&self) -> &OpenAiCompatibleConfig {
        &self.config
    }

    /// Resolves the config a request must use: the account's own config when
    /// the caller supplied one, falling back to the construction config only
    /// for direct adapter use (tests, tools). `AppRuntime` constructs these
    /// adapters from `OpenAiCompatibleConfig::default()`, whose base URL is a
    /// placeholder host, so the fallback must never win on the refresh path.
    fn effective_config<'a>(&'a self, ctx: &'a FetchContext) -> &'a OpenAiCompatibleConfig {
        ctx.config.as_ref().unwrap_or(&self.config)
    }

    /// Calls `GET {base}/v1/models` — one request that answers health and
    /// identity at once and returns the ratelimit headers from the response.
    async fn probe(
        &self,
        config: &OpenAiCompatibleConfig,
        credentials: &CredentialStore,
    ) -> ProviderResult<(
        HealthStatus,
        Option<AccountIdentity>,
        std::collections::BTreeMap<String, String>,
    )> {
        let url = endpoint_url(config)?;
        let headers = request_headers(config, credentials)?;
        let http = self.client.route(&config.region);
        let request = http
            .get(url)
            .headers(headers)
            .header("accept", "application/json");
        let response = http.send_capped(request).await?;
        let status = response.status;
        let identity = match status {
            200..=299 => HealthStatus::Healthy,
            401 | 403 => return Err(auth_error(status)),
            429 => HealthStatus::Degraded,
            500..=599 => HealthStatus::Unhealthy,
            _ => HealthStatus::Unknown,
        };
        let account = if (200..=299).contains(&status) {
            models_identity(&response.body).ok()
        } else {
            None
        };
        Ok((identity, account, response.headers))
    }
    /// Credential verdict for a candidate key, through the same models
    /// probe the refresh uses. A transport outage or rate limit says
    /// nothing about the credential and must never read as a rejection.
    pub async fn probe_credential(
        &self,
        config: &OpenAiCompatibleConfig,
        credentials: &CredentialStore,
    ) -> ProviderResult<crate::scheduler::CredentialVerdict> {
        let verdict = |health: HealthStatus| match health {
            HealthStatus::Healthy => crate::scheduler::CredentialVerdict::Verified,
            HealthStatus::Degraded => crate::scheduler::CredentialVerdict::Indeterminate(
                ProviderError::rate_limited(429, None),
            ),
            HealthStatus::Unhealthy => {
                crate::scheduler::CredentialVerdict::Indeterminate(ProviderError::new(
                    ProviderErrorKind::ProviderUnavailable,
                    "Anthropic API answered with a server error",
                ))
            }
            HealthStatus::Unknown => crate::scheduler::CredentialVerdict::Indeterminate(
                ProviderError::invalid_response("models probe answered with an unexpected status"),
            ),
        };
        match self.probe(config, credentials).await {
            Ok((health, _, _)) => Ok(verdict(health)),
            // Auth rejections are the only errors that prove the credential
            // was refused; everything else stays indeterminate.
            Err(error)
                if matches!(
                    error.code,
                    ProviderErrorKind::AuthExpired | ProviderErrorKind::AuthRequired
                ) =>
            {
                Ok(crate::scheduler::CredentialVerdict::Rejected(error))
            }
            Err(error) => Ok(crate::scheduler::CredentialVerdict::Indeterminate(error)),
        }
    }
}

#[async_trait::async_trait]
impl ProviderAdapter for AnthropicAdapter {
    fn descriptor(&self) -> ProviderDescriptor {
        let mut descriptor = self.config.descriptor();
        descriptor.capabilities.model_catalog = true;
        descriptor.capabilities.quota = false;
        descriptor.capabilities.usage = false;
        descriptor.capabilities.balance = false;
        descriptor.capabilities.reset_at = false;
        descriptor
    }

    async fn validate_account(&self, _account: &AccountContext) -> ProviderResult<AccountIdentity> {
        Err(ProviderError::new(
            ProviderErrorKind::UnsupportedCapability,
            "validate_account runs through fetch_quota on the Anthropic adapter",
        ))
    }

    /// The models probe is the quota source: ratelimit headers, when the
    /// deployment reports them, become window snapshots; a response that lacks
    /// them yields nothing rather than a zero.
    async fn fetch_quota(
        &self,
        account: &AccountContext,
        ctx: &FetchContext,
    ) -> ProviderResult<QuotaSnapshotSet> {
        let credentials = ctx.credentials.as_ref().ok_or_else(|| {
            ProviderError::new(
                ProviderErrorKind::CredentialError,
                "Anthropic adapter requires a credential store",
            )
        })?;
        let (health, identity, headers) =
            self.probe(self.effective_config(ctx), credentials).await?;
        if health == HealthStatus::Unhealthy {
            return Err(ProviderError::new(
                ProviderErrorKind::ProviderUnavailable,
                "Anthropic API answered with a server error",
            ));
        }
        let observed_at = unix_seconds();
        let mut snapshots = ratelimit_snapshots(&headers, observed_at);
        for snapshot in &mut snapshots {
            snapshot.account_id = Some(account.account_id.clone());
        }
        if snapshots.is_empty() && identity.is_none() {
            // Probe succeeded but exposed nothing observable: that is a valid
            // L2 answer, surfaced as an explicitly unknown snapshot set.
            let mut unknown = QuotaSnapshot::unknown();
            unknown.account_id = Some(account.account_id.clone());
            unknown.metric_name = Some("Anthropic API".to_owned());
            unknown.status = SnapshotStatus::Unavailable;
            return Ok(QuotaSnapshotSet::new(vec![unknown]));
        }
        Ok(QuotaSnapshotSet::new(snapshots))
    }

    async fn fetch_usage(
        &self,
        _account: &AccountContext,
        _range: UsageRange,
        _ctx: &FetchContext,
    ) -> ProviderResult<Vec<UsagePoint>> {
        // No documented per-key usage endpoint; the history pipeline records
        // client-side instead.
        Ok(Vec::new())
    }

    async fn health_check(
        &self,
        _account: &AccountContext,
        ctx: &FetchContext,
    ) -> ProviderResult<HealthStatus> {
        let credentials = ctx.credentials.as_ref().ok_or_else(|| {
            ProviderError::new(
                ProviderErrorKind::CredentialError,
                "Anthropic adapter requires a credential store",
            )
        })?;
        let (health, _, _) = self.probe(self.effective_config(ctx), credentials).await?;
        Ok(health)
    }
}

/// Maps documented ratelimit headers to windowed quota snapshots.
fn ratelimit_snapshots(
    headers: &std::collections::BTreeMap<String, String>,
    observed_at: u64,
) -> Vec<QuotaSnapshot> {
    let mut snapshots = Vec::new();
    for (prefix, tag, span_seconds, unit) in RATE_LIMIT_PREFIXES {
        let limit = header_value(headers, &format!("{prefix}-limit"));
        let remaining = header_value(headers, &format!("{prefix}-remaining"));
        let reset = header_value(headers, &format!("{prefix}-reset"));
        let (Some(limit), Some(remaining)) = (limit, remaining) else {
            continue;
        };
        // Header values are provider-controlled: `"NaN"`, `"inf"` and absurd
        // magnitudes all parse as `f64`, but a non-finite or out-of-range
        // figure would persist into snapshots/history and can break the JSON
        // IPC contract downstream. Reject anything outside the same bounds
        // the JSON field parsers enforce; a bad pair is skipped, not guessed.
        let (Ok(limit), Ok(remaining)) = (limit.parse::<f64>(), remaining.parse::<f64>()) else {
            continue;
        };
        let (Some(limit), Some(remaining)) = (
            crate::domain::provider::bounded_number(limit),
            crate::domain::provider::bounded_number(remaining),
        ) else {
            continue;
        };
        if limit <= 0.0 || remaining < 0.0 {
            continue;
        }
        let mut snapshot = QuotaSnapshot::unknown();
        snapshot.id = Some(format!("anthropic-{tag}"));
        snapshot.metric_id = Some(format!("ratelimit-{tag}"));
        snapshot.metric_name = Some(format!("Anthropic {tag} 速率窗口"));
        snapshot.unit = Some(unit);
        snapshot.limit = Some(limit);
        snapshot.remaining = Some(remaining);
        if remaining <= limit {
            snapshot.used = Some((limit - remaining).max(0.0));
        }
        // The reset header is an RFC 3339 instant per the rate-limits docs.
        // A zero span means the docs do not pin a window length: keep the
        // reset but leave the window type unset instead of guessing.
        let (window_type, duration) = if span_seconds > 0 {
            (Some(WindowType::Rolling), Some(span_seconds))
        } else {
            (None, None)
        };
        snapshot.window = Some(crate::domain::provider::QuotaWindow {
            window_type,
            duration_seconds: duration,
            starts_at: None,
            ends_at: None,
            reset_at: reset.clone(),
        });
        snapshot.reset_at = reset;
        snapshot.observed_at = Some(rfc3339_from_unix(observed_at));
        snapshot.source = crate::domain::provider::DataSource::OfficialApi;
        snapshot.confidence = Confidence::Exact;
        snapshot.status = SnapshotStatus::Available;
        snapshots.push(snapshot);
    }
    snapshots
}

fn header_value(
    headers: &std::collections::BTreeMap<String, String>,
    name: &str,
) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

/// Extracts a display identity from the models payload without retaining it.
fn models_identity(body: &str) -> Result<AccountIdentity, ()> {
    let parsed: serde_json::Value = serde_json::from_str(body).map_err(|_| ())?;
    let count = parsed
        .get("data")
        .and_then(|data| data.as_array())
        .map_or(0, std::vec::Vec::len);
    if count == 0 {
        return Err(());
    }
    Ok(AccountIdentity {
        account_id: String::new(),
        provider_id: "anthropic".to_owned(),
        display_name: Some(format!("{count} models available")),
    })
}

fn endpoint_url(config: &OpenAiCompatibleConfig) -> ProviderResult<Url> {
    let endpoint = config.models_endpoint.as_deref().unwrap_or("/v1/models");
    let base = Url::parse(&config.base_url).map_err(|_| {
        ProviderError::new(
            ProviderErrorKind::ConfigInvalid,
            "base URL is not a valid absolute URL",
        )
    })?;
    base.join(endpoint.trim_start_matches('/')).map_err(|_| {
        ProviderError::new(
            ProviderErrorKind::ConfigInvalid,
            "models endpoint is not a valid relative path",
        )
    })
}

fn request_headers(
    config: &OpenAiCompatibleConfig,
    credentials: &CredentialStore,
) -> ProviderResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    let Some(reference) = config.credential_ref.as_deref() else {
        return Err(ProviderError::new(
            ProviderErrorKind::CredentialError,
            "Anthropic adapter requires a credential reference",
        ));
    };
    let secret = credentials
        .resolve(reference)
        .map_err(map_credential_error)?;
    headers.insert(
        "x-api-key",
        HeaderValue::from_str(secret.as_str()).map_err(|_| {
            ProviderError::new(
                ProviderErrorKind::ConfigInvalid,
                "credential value is not a valid header value",
            )
        })?,
    );
    headers.insert(
        HeaderName::from_static("anthropic-version"),
        HeaderValue::from_static(ANTHROPIC_VERSION),
    );
    Ok(headers)
}

fn auth_error(status: u16) -> ProviderError {
    ProviderError::new(
        ProviderErrorKind::AuthExpired,
        "Anthropic rejected the API key",
    )
    .with_status(status)
}

fn map_credential_error(error: CredentialError) -> ProviderError {
    ProviderError::new(
        ProviderErrorKind::CredentialError,
        format!("credential resolution failed: {error}"),
    )
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

/// Seconds since the epoch → RFC 3339 UTC, without pulling a date library.
fn rfc3339_from_unix(seconds: u64) -> String {
    let days = seconds / 86_400;
    let secs_of_day = seconds % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm), valid for the epoch range.
    let z = i64::try_from(days).unwrap_or(i64::MAX) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    fn fixture_headers() -> BTreeMap<String, String> {
        [
            ("content-type", "application/json"),
            ("anthropic-ratelimit-unified-5h-limit", "800"),
            ("anthropic-ratelimit-unified-5h-remaining", "672"),
            (
                "anthropic-ratelimit-unified-5h-reset",
                "2026-10-12T12:00:00Z",
            ),
            ("anthropic-ratelimit-unified-7d-limit", "20000"),
            ("anthropic-ratelimit-unified-7d-remaining", "18000"),
            (
                "anthropic-ratelimit-unified-7d-reset",
                "2026-10-16T00:00:00Z",
            ),
            ("request-id", "req_01"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    #[test]
    fn ratelimit_headers_map_to_windowed_snapshots() {
        let snapshots = ratelimit_snapshots(&fixture_headers(), 1_790_000_000);
        assert_eq!(snapshots.len(), 2);
        let five = &snapshots[0];
        assert_eq!(five.metric_id.as_deref(), Some("ratelimit-5h"));
        assert_eq!(five.limit, Some(800.0));
        assert_eq!(five.remaining, Some(672.0));
        assert_eq!(five.used, Some(128.0));
        assert_eq!(five.unit, Some(QuotaUnit::Token));
        assert_eq!(
            five.window.as_ref().and_then(|w| w.duration_seconds),
            Some(5 * 3600)
        );
        assert_eq!(
            five.window.as_ref().and_then(|w| w.window_type),
            Some(WindowType::Rolling)
        );
        assert_eq!(five.reset_at.as_deref(), Some("2026-10-12T12:00:00Z"));
        let weekly = &snapshots[1];
        assert_eq!(weekly.remaining, Some(18_000.0));
        assert_eq!(
            weekly.window.as_ref().and_then(|w| w.duration_seconds),
            Some(7 * 86_400)
        );
    }

    /// Provider-controlled header text must never become a non-finite or
    /// out-of-range quota figure: `"NaN"`/`"inf"` parse as `f64`, and an
    /// infinity would survive `SQLite` and break the JSON IPC contract.
    #[test]
    fn non_finite_or_absurd_header_values_are_rejected() {
        for (limit, remaining) in [
            ("NaN", "1"),
            ("1", "NaN"),
            ("inf", "1"),
            ("1", "inf"),
            ("1e300", "1"),
            ("1", "1e300"),
            ("0", "0"),
            ("-1", "0"),
            ("100", "-5"),
        ] {
            let headers = BTreeMap::from([
                (
                    "anthropic-ratelimit-tokens-limit".to_owned(),
                    limit.to_owned(),
                ),
                (
                    "anthropic-ratelimit-tokens-remaining".to_owned(),
                    remaining.to_owned(),
                ),
            ]);
            assert!(
                ratelimit_snapshots(&headers, 1_790_000_000).is_empty(),
                "limit={limit} remaining={remaining} must be skipped"
            );
        }
        // A zero remaining (fully consumed) is valid and must still map.
        let exhausted = BTreeMap::from([
            (
                "anthropic-ratelimit-tokens-limit".to_owned(),
                "100".to_owned(),
            ),
            (
                "anthropic-ratelimit-tokens-remaining".to_owned(),
                "0".to_owned(),
            ),
        ]);
        let snapshots = ratelimit_snapshots(&exhausted, 1_790_000_000);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].remaining, Some(0.0));
        assert_eq!(snapshots[0].used, Some(100.0));
    }

    #[test]
    fn documented_tokens_and_requests_headers_become_snapshots() {
        // The plain `anthropic-ratelimit-tokens-*` / `-requests-*` headers are
        // the ones the current rate-limits page documents; their window span
        // is provider-defined, so no span may be invented.
        let headers = BTreeMap::from([
            (
                "anthropic-ratelimit-tokens-limit".to_owned(),
                "40000".to_owned(),
            ),
            (
                "anthropic-ratelimit-tokens-remaining".to_owned(),
                "30000".to_owned(),
            ),
            (
                "anthropic-ratelimit-tokens-reset".to_owned(),
                "2026-11-01T12:00:00Z".to_owned(),
            ),
            (
                "anthropic-ratelimit-requests-limit".to_owned(),
                "50".to_owned(),
            ),
            (
                "anthropic-ratelimit-requests-remaining".to_owned(),
                "45".to_owned(),
            ),
            (
                "anthropic-ratelimit-requests-reset".to_owned(),
                "2026-11-01T09:05:00Z".to_owned(),
            ),
        ]);
        let snapshots = ratelimit_snapshots(&headers, 1_790_000_000);
        assert_eq!(snapshots.len(), 2);
        let tokens = &snapshots[0];
        assert_eq!(tokens.unit, Some(QuotaUnit::Token));
        assert_eq!(tokens.limit, Some(40_000.0));
        assert_eq!(tokens.remaining, Some(30_000.0));
        let window = tokens.window.as_ref().expect("window present");
        assert_eq!(window.duration_seconds, None, "no span may be invented");
        assert_eq!(window.window_type, None);
        assert_eq!(window.reset_at.as_deref(), Some("2026-11-01T12:00:00Z"));
        let requests = &snapshots[1];
        assert_eq!(requests.unit, Some(QuotaUnit::Request));
        assert_eq!(requests.used, Some(5.0));
    }

    #[test]
    fn missing_headers_yield_no_invented_zeroes() {
        let headers = BTreeMap::from([("request-id".to_owned(), "req_01".to_owned())]);
        assert_eq!(ratelimit_snapshots(&headers, 1), [] as [QuotaSnapshot; 0]);
        let partial = BTreeMap::from([(
            "anthropic-ratelimit-unified-5h-limit".to_owned(),
            "800".to_owned(),
        )]);
        assert_eq!(ratelimit_snapshots(&partial, 1), [] as [QuotaSnapshot; 0]);
    }

    #[test]
    fn malformed_header_values_are_skipped_not_zeroed() {
        let headers = BTreeMap::from([
            (
                "anthropic-ratelimit-unified-5h-limit".to_owned(),
                "abc".to_owned(),
            ),
            (
                "anthropic-ratelimit-unified-5h-remaining".to_owned(),
                "10".to_owned(),
            ),
        ]);
        assert_eq!(ratelimit_snapshots(&headers, 1), [] as [QuotaSnapshot; 0]);
    }

    #[test]
    fn models_identity_counts_entries_and_rejects_empty() {
        let body = r#"{"data":[{"id":"claude-sonnet-4"},{"id":"claude-opus-4"}]}"#;
        let identity = models_identity(body).expect("identity");
        assert_eq!(identity.provider_id, "anthropic");
        assert_eq!(identity.display_name.as_deref(), Some("2 models available"));
        assert!(models_identity(r#"{"data":[]}"#).is_err());
        assert!(models_identity("not json").is_err());
    }

    #[test]
    fn rfc3339_conversion_matches_known_instants() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_760_140_800), "2025-10-11T00:00:00Z");
        assert_eq!(rfc3339_from_unix(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn effective_config_prefers_the_account_config_over_the_placeholder() {
        // AppRuntime constructs this adapter from the default config, whose
        // base URL is a placeholder; the account config supplied through the
        // fetch context must win, or every refresh targets the wrong host.
        let placeholder = OpenAiCompatibleConfig::default();
        assert!(placeholder.base_url.contains("example.invalid"));
        let adapter = AnthropicAdapter::with_default_limits(placeholder.clone()).expect("adapter");

        let account = OpenAiCompatibleConfig::new(
            "anthropic:account-1",
            "Anthropic",
            "https://api.anthropic.com/v1",
        );
        let ctx = FetchContext {
            config: Some(account.clone()),
            ..FetchContext::default()
        };
        assert_eq!(
            adapter.effective_config(&ctx).base_url,
            "https://api.anthropic.com/v1"
        );

        // Without an account config the construction config is the fallback
        // (direct adapter use in tests and tools).
        let bare = FetchContext::default();
        assert_eq!(
            adapter.effective_config(&bare).base_url,
            placeholder.base_url
        );
    }

    #[test]
    fn probe_url_follows_the_effective_config() {
        let adapter = AnthropicAdapter::with_default_limits(OpenAiCompatibleConfig::default())
            .expect("adapter");
        let mut account = OpenAiCompatibleConfig::new(
            "anthropic:account-2",
            "Anthropic",
            "https://api.anthropic.com/v1",
        );
        account.models_endpoint = Some("/v1/models".to_owned());
        let ctx = FetchContext {
            config: Some(account),
            ..FetchContext::default()
        };
        let url = endpoint_url(adapter.effective_config(&ctx)).expect("probe url");
        assert_eq!(url.as_str(), "https://api.anthropic.com/v1/models");
        assert!(!url.as_str().contains("example.invalid"));
    }

    #[test]
    fn descriptor_reports_honest_l2_capabilities() {
        let mut config =
            OpenAiCompatibleConfig::new("anthropic", "Anthropic", "https://api.anthropic.com/v1");
        config.models_endpoint = Some("/v1/models".to_owned());
        config.api_key_header = "x-api-key".to_owned();
        let adapter = AnthropicAdapter::with_default_limits(config).expect("adapter");
        let capabilities = adapter.descriptor().capabilities;
        assert!(capabilities.model_catalog);
        assert!(!capabilities.quota);
        assert!(!capabilities.usage);
        assert!(!capabilities.balance);
        assert!(!capabilities.reset_at);
    }
}
