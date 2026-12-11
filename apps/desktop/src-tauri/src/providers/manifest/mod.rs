// Declarative YAML manifest adapter
use crate::domain::provider::{OpenAiCompatibleConfig, ProviderCapabilities, ProviderRegion};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;

/// Manifest schema version this build understands. Packs without the field
/// predate versioning and are treated as version 1; a newer version is
/// rejected with a clear reason instead of being parsed with missing
/// semantics. Bumping this constant is a breaking change that needs a
/// migration note in the repository documentation.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Default for packs written before `schemaVersion` existed.
const fn default_schema_version() -> u32 {
    MANIFEST_SCHEMA_VERSION
}

/// YAML manifest for OpenAI-compatible providers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderManifest {
    /// Declarative schema version. Missing means the legacy (version 1)
    /// layout; callers should write it explicitly.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub version: u32,
    pub name: String,
    pub category: Option<String>,
    pub region: Option<String>,
    pub auth: Vec<String>,
    pub base_url: String,
    pub api_key_header: Option<String>,
    pub endpoints: ManifestEndpoints,
    pub mapping: Option<ManifestMapping>,
    pub network: Option<ManifestNetwork>,
    /// `docs/09` capability-matrix metadata; optional so older manifests parse.
    #[serde(default)]
    pub capability: Option<ManifestCapability>,
    /// Wire protocol of the provider API: `openai-compatible` (default),
    /// `anthropic`, `google-ai`, … Account creation is gated to protocols the
    /// adapter actually speaks.
    #[serde(default)]
    pub api_format: Option<String>,
    /// Gateways have no fixed base URL; the user supplies one at setup.
    #[serde(default)]
    pub custom_base_url: Option<bool>,
    /// Groups platform variants of one brand under a single picker capsule
    /// (`zhipu` covers the 国内版/国际版 pair). Absent = the manifest is
    /// its own brand.
    #[serde(default)]
    pub brand: Option<String>,
    /// The platform label shown in a brand's variant list (`国内版`,
    /// `OpenAI 兼容`). Absent = this manifest is the brand's default face.
    #[serde(default)]
    pub variant: Option<String>,
}

/// `docs/09` capability-matrix metadata for one provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestCapability {
    /// L4 full quota > L3 usage/balance > L2 health/model > L1 custom.
    pub level: Option<String>,
    pub account_types: Vec<String>,
    pub quota_units: Vec<String>,
    pub target_windows: Vec<String>,
    pub priority: Option<String>,
    /// Date (YYYY-MM-DD) the provider surface was last verified against its
    /// fixtures and real API. Absent means "never recorded" — the README
    /// generator and matrix surface that honestly instead of implying a
    /// standing verification.
    #[serde(default)]
    pub last_verified_at: Option<String>,
}

impl ManifestCapability {
    /// Normalized level id (`L1`..`L4`); unknown or missing means L1 custom.
    pub fn level_id(&self) -> &str {
        match self.level.as_deref() {
            Some(level @ ("L4" | "L3" | "L2")) => level,
            _ => "L1",
        }
    }
}

fn level_rank(level: &str) -> u8 {
    match level {
        "L4" => 4,
        "L3" => 3,
        "L2" => 2,
        _ => 1,
    }
}

/// Endpoint paths declared in the manifest.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEndpoints {
    pub models: Option<String>,
    pub balance: Option<String>,
    pub usage: Option<String>,
    pub quota: Option<String>,
    pub reset: Option<String>,
}

/// Field mapping configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestMapping {
    pub balance: Option<ManifestFieldMapping>,
    pub usage: Option<ManifestFieldMapping>,
    /// Extra named value mappings from the same response (a provider that
    /// reports several account figures at once); each becomes its own metric.
    #[serde(default)]
    pub metrics: Option<Vec<ManifestFieldMapping>>,
    /// How to read a dedicated reset endpoint's timestamp. Declared, never
    /// inferred: the timestamp format must be one of the three known units.
    #[serde(default)]
    pub reset: Option<ManifestResetMapping>,
}

/// Reset-endpoint mapping: where the timestamp lives, how to read it, and
/// which window it belongs to.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestResetMapping {
    /// Dot-path to the raw timestamp value.
    pub value: String,
    /// `rfc3339` (default), `unix_seconds`, or `unix_millis`.
    pub timestamp_format: Option<String>,
    /// Optional dot-path whose value identifies the target metric/window.
    /// Without it the reset stays an account-level observation.
    pub window_id: Option<String>,
}

/// Single field mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFieldMapping {
    pub value: String,
    pub unit: Option<String>,
    pub currency: Option<String>,
    /// Which snapshot slot the value feeds: `used` (default), `remaining`,
    /// or `limit`.
    pub role: Option<String>,
    /// Display name for a `metrics` entry (`充值余额`, `赠送余额`, …).
    pub name: Option<String>,
}

/// Network configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestNetwork {
    /// Provider-suggested request timeout in milliseconds. Metadata only:
    /// request timeouts come from each adapter's `AdapterLimits`, and this
    /// value is deliberately not a refresh interval.
    pub timeout_ms: Option<u64>,
    /// Parsed for schema compatibility, but the shared transport always
    /// denies redirects. `Some(true)` is rejected at load time with a clear
    /// reason instead of being silently ignored.
    pub follow_redirects: Option<bool>,
}

/// Upper bound on the named `mapping.metrics` list. Each entry becomes a
/// snapshot; an unbounded list is a data file pretending to be a schema.
const MAX_MANIFEST_METRICS: usize = 16;
/// Dot-path segments a mapping may walk. Deep paths are a stack-overflow and
/// accidental-traversal risk with no legitimate provider shape behind them.
const MAX_MAPPING_PATH_DEPTH: usize = 8;
/// Longest single dot-path segment.
const MAX_MAPPING_SEGMENT_CHARS: usize = 64;
/// Units the mapped parser understands. A declared unit outside this set
/// would make every refresh silently produce no metric, so it is a load-time
/// error instead.
const SUPPORTED_MAPPING_UNITS: [&str; 9] = [
    "token", "tokens", "credit", "credits", "request", "requests", "currency", "usd", "percent",
];

fn validate_mapping_path(label: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().count() > 128 {
        return Err(format!("{label} must be 1-128 characters"));
    }
    if value.chars().any(char::is_whitespace) {
        return Err(format!("{label} must not contain whitespace"));
    }
    let segments: Vec<&str> = value.split('.').collect();
    if segments.len() > MAX_MAPPING_PATH_DEPTH {
        return Err(format!(
            "{label} may have at most {MAX_MAPPING_PATH_DEPTH} dot-path segments"
        ));
    }
    if segments
        .iter()
        .any(|segment| segment.is_empty() || segment.chars().count() > MAX_MAPPING_SEGMENT_CHARS)
    {
        return Err(format!(
            "{label} segments must be 1-{MAX_MAPPING_SEGMENT_CHARS} characters"
        ));
    }
    Ok(())
}

fn validate_manifest_field(label: &str, field: &ManifestFieldMapping) -> Result<(), String> {
    validate_mapping_path(&format!("{label}.value"), &field.value)?;
    if let Some(unit) = field.unit.as_deref()
        && !SUPPORTED_MAPPING_UNITS.contains(&unit)
    {
        return Err(format!(
            "{label}.unit `{unit}` is not a supported quota unit"
        ));
    }
    if let Some(currency) = field.currency.as_deref()
        && (currency.trim().is_empty() || currency.chars().count() > 8)
    {
        return Err(format!("{label}.currency must be 1-8 characters"));
    }
    if let Some(role) = field.role.as_deref()
        && !matches!(role, "used" | "remaining" | "limit")
    {
        return Err(format!(
            "{label}.role `{role}` must be used, remaining, or limit"
        ));
    }
    if let Some(name) = field.name.as_deref()
        && (name.trim().is_empty() || name.chars().count() > 64)
    {
        return Err(format!("{label}.name must be 1-64 characters"));
    }
    Ok(())
}

impl ProviderManifest {
    /// Parse a YAML manifest string.
    ///
    /// # Security
    /// Manifests are trusted input from the application's own configuration.
    /// Untrusted YAML with deeply nested structures could cause a stack overflow;
    /// callers should validate the source before parsing.
    pub fn from_yaml(yaml: &str) -> Result<Self, serde_yaml::Error> {
        serde_yaml::from_str(yaml)
    }

    /// The declared capability level clamped to what the declared endpoints
    /// can actually support. `docs/09` defines the levels by endpoint reach:
    /// L4 full quota needs a quota endpoint plus usage plus reset, L3 needs a
    /// readable usage or balance, L2 needs a models endpoint. Clamping keeps
    /// a community manifest from advertising a level its endpoints cannot
    /// deliver; the audited builtin manifests declare within their bounds,
    /// which a test asserts.
    pub fn effective_capability_level(&self) -> Option<String> {
        let ceiling = if self.endpoints.quota.is_some()
            && self.endpoints.usage.is_some()
            && self.endpoints.reset.is_some()
        {
            "L4"
        } else if self.endpoints.usage.is_some() || self.endpoints.balance.is_some() {
            "L3"
        } else if self.endpoints.models.is_some() {
            "L2"
        } else {
            "L1"
        };
        self.capability.as_ref().map(|capability| {
            let declared = capability.level_id();
            if level_rank(declared) > level_rank(ceiling) {
                ceiling.to_owned()
            } else {
                declared.to_owned()
            }
        })
    }

    /// Network policy the transport cannot honor, as a user-presentable
    /// reason. Loading boundaries (community packs, embedded manifests)
    /// reject the manifest instead of silently ignoring the flag.
    pub fn unsupported_network_request(&self) -> Option<String> {
        if self
            .network
            .as_ref()
            .and_then(|network| network.follow_redirects)
            == Some(true)
        {
            return Some(
                "followRedirects: true is not supported; redirects are always denied".to_owned(),
            );
        }
        None
    }

    /// Field-level bounds every manifest must satisfy before it can register.
    ///
    /// These are structural limits — id format, name and mapping lengths,
    /// timeout range — not transport policy (see
    /// [`ProviderManifest::unsupported_network_request`]). Both load
    /// boundaries call this so a hand-edited pack fails with the offending
    /// field named instead of registering garbage that breaks later.
    pub fn validate_schema_bounds(&self) -> Result<(), String> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "unsupported schemaVersion {} (this build supports {MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        // Only API-key auth is implemented. A pack declaring OAuth or a
        // browser session would advertise a login flow the app cannot run;
        // refuse it instead of falling back to an API key silently.
        if self.auth.is_empty() || self.auth.len() > 4 {
            return Err("auth must list 1-4 supported methods".to_owned());
        }
        if let Some(method) = self.auth.iter().find(|method| method.as_str() != "api_key") {
            return Err(format!(
                "unsupported auth method `{method}` (only api_key is implemented)"
            ));
        }
        let id_valid = !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !self.id.starts_with('-')
            && !self.id.ends_with('-');
        if !id_valid {
            return Err(format!(
                "id `{}` must be 1-64 characters of lowercase letters, digits, and hyphens, not starting or ending with a hyphen",
                self.id
            ));
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 64 {
            return Err("name must be 1-64 characters".to_owned());
        }
        if self.base_url.chars().count() > 512 {
            return Err("baseUrl must be at most 512 characters".to_owned());
        }
        if let Some(verified) = self
            .capability
            .as_ref()
            .and_then(|capability| capability.last_verified_at.as_deref())
        {
            let parsed = chrono::NaiveDate::parse_from_str(verified, "%Y-%m-%d")
                .map_err(|_| "capability.lastVerifiedAt must be YYYY-MM-DD".to_owned())?;
            if parsed > chrono::Utc::now().date_naive() {
                return Err("capability.lastVerifiedAt must not be in the future".to_owned());
            }
        }
        if let Some(timeout_ms) = self.network.as_ref().and_then(|n| n.timeout_ms)
            && !(1_000..=120_000).contains(&timeout_ms)
        {
            return Err(format!(
                "network.timeoutMs {timeout_ms} must be between 1000 and 120000"
            ));
        }
        if let Some(mapping) = self.mapping.as_ref() {
            for (kind, field) in [("balance", &mapping.balance), ("usage", &mapping.usage)] {
                if let Some(field) = field {
                    validate_manifest_field(&format!("mapping.{kind}"), field)?;
                }
            }
            if let Some(reset) = mapping.reset.as_ref() {
                validate_mapping_path("mapping.reset.value", &reset.value)?;
                if let Some(format) = reset.timestamp_format.as_deref()
                    && !matches!(format, "rfc3339" | "unix_seconds" | "unix_millis")
                {
                    return Err(format!(
                        "mapping.reset.timestampFormat `{format}` must be rfc3339, unix_seconds, or unix_millis"
                    ));
                }
                if let Some(window_id) = reset.window_id.as_deref() {
                    validate_mapping_path("mapping.reset.windowId", window_id)?;
                }
            }
            let metrics = mapping.metrics.as_deref().unwrap_or_default();
            if metrics.len() > MAX_MANIFEST_METRICS {
                return Err(format!(
                    "mapping.metrics may declare at most {MAX_MANIFEST_METRICS} entries"
                ));
            }
            for (index, metric) in metrics.iter().enumerate() {
                validate_manifest_field(&format!("mapping.metrics[{index}]"), metric)?;
                let name = metric.name.as_deref().unwrap_or_default().trim();
                if name.is_empty() || name.chars().count() > 64 {
                    return Err(format!(
                        "mapping.metrics[{index}].name must be 1-64 characters"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The complete registration contract, checked in one place at every
    /// load boundary: schema bounds, transport policy, wire protocol,
    /// endpoint paths, auth header name, and base URL. A manifest that fails
    /// here never reaches the provider picker, so a malformed pack cannot
    /// survive until account creation or the first request to fail.
    ///
    /// Errors name the file's field and never echo secret material (the
    /// header *value* is the secret and is not part of a manifest).
    pub fn validate_for_registration(&self) -> Result<(), String> {
        self.validate_schema_bounds()?;
        if let Some(reason) = self.unsupported_network_request() {
            return Err(reason);
        }
        let format = self.api_format.as_deref().unwrap_or("openai-compatible");
        if !matches!(format, "openai-compatible" | "anthropic" | "google-ai") {
            return Err(format!("unsupported wire protocol `{format}`"));
        }
        for (name, path) in [
            ("endpoints.models", self.endpoints.models.as_deref()),
            ("endpoints.quota", self.endpoints.quota.as_deref()),
            ("endpoints.usage", self.endpoints.usage.as_deref()),
            ("endpoints.balance", self.endpoints.balance.as_deref()),
            ("endpoints.reset", self.endpoints.reset.as_deref()),
        ] {
            if let Some(path) = path {
                crate::domain::provider::validate_relative_endpoint_path(name, path)?;
            }
        }
        if let Some(header) = self.api_key_header.as_deref() {
            crate::domain::provider::validate_header_name("apiKeyHeader", header)?;
        }
        if let Some(brand) = self.brand.as_deref() {
            let valid = !brand.is_empty()
                && brand.len() <= 64
                && brand
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !brand.starts_with('-')
                && !brand.ends_with('-');
            if !valid {
                return Err(format!(
                    "brand `{brand}` must be 1-64 characters of lowercase letters, digits, and hyphens"
                ));
            }
        }
        if let Some(variant) = self.variant.as_deref() {
            let valid = !variant.trim().is_empty()
                && variant.chars().count() <= 32
                && !variant.chars().any(char::is_control);
            if !valid {
                return Err("variant must be 1-32 characters without control characters".to_owned());
            }
        }
        validate_registration_base_url(&self.base_url)?;
        Ok(())
    }

    /// Convert the manifest to an `OpenAiCompatibleConfig`.
    pub fn to_config(&self) -> OpenAiCompatibleConfig {
        let region = self
            .region
            .as_deref()
            .and_then(|r| match r {
                "global" => Some(ProviderRegion::Global),
                "north_america" => Some(ProviderRegion::NorthAmerica),
                "europe" => Some(ProviderRegion::Europe),
                "asia_pacific" => Some(ProviderRegion::AsiaPacific),
                "china" => Some(ProviderRegion::China),
                _ => None,
            })
            .unwrap_or_default();

        let mut capabilities = ProviderCapabilities::none();
        capabilities.api_key = self.auth.iter().any(|a| a == "api_key");
        capabilities.open_ai_compatible = true;
        capabilities.model_catalog = self.endpoints.models.is_some();
        capabilities.balance = self.endpoints.balance.is_some();
        capabilities.usage = self.endpoints.usage.is_some();
        capabilities.quota = self.endpoints.quota.is_some();
        capabilities.reset_at = self.endpoints.reset.is_some();

        // `network.timeout_ms` historically leaked into `default_refresh`
        // here, turning a 10,000 ms request-timeout wish into a 10 s refresh
        // cadence. The two are different concerns: the refresh interval is
        // the scheduler default, and request timeouts belong to the shared
        // transport's per-adapter limits.
        let default_refresh = Duration::from_secs(300);

        let field_mappings = self.mapping.as_ref().map(|mapping| {
            let to_domain = |field: &ManifestFieldMapping| crate::domain::provider::FieldMapping {
                value: field.value.clone(),
                unit: field.unit.clone(),
                currency: field.currency.clone(),
                role: field.role.clone(),
                name: field.name.clone(),
            };
            crate::domain::provider::FieldMappings {
                balance: mapping.balance.as_ref().map(to_domain),
                usage: mapping.usage.as_ref().map(to_domain),
                metrics: mapping.metrics.iter().flatten().map(to_domain).collect(),
                reset: mapping.reset.as_ref().map(|reset| {
                    crate::domain::provider::ResetFieldMapping {
                        value: reset.value.clone(),
                        timestamp_format: reset.timestamp_format.clone(),
                        window_id: reset.window_id.clone(),
                    }
                }),
            }
        });
        OpenAiCompatibleConfig {
            id: self.id.clone(),
            display_name: self.name.clone(),
            region,
            base_url: self.base_url.clone(),
            credential_ref: None,
            auth_method: crate::domain::provider::AuthMethod::ApiKey,
            api_key_header: self
                .api_key_header
                .clone()
                .unwrap_or_else(|| "Authorization".to_owned()),
            models_endpoint: self.endpoints.models.clone(),
            balance_endpoint: self.endpoints.balance.clone(),
            usage_endpoint: self.endpoints.usage.clone(),
            quota_endpoint: self.endpoints.quota.clone(),
            reset_endpoint: self.endpoints.reset.clone(),
            docs_url: None,
            default_refresh,
            capabilities,
            field_mappings,
            api_format: match crate::domain::provider::WireFormat::parse(
                self.api_format.as_deref().unwrap_or("openai-compatible"),
            ) {
                Some(crate::domain::provider::WireFormat::OpenAiCompatible) | None => None,
                Some(format) => Some(format.as_str().to_owned()),
            },
            // A manifest never ships LAN consent; a user-supplied gateway
            // host is approved on the account creation path and overwritten
            // there.
            allow_private_network: None,
        }
    }
}

/// A registered manifest's base URL must be an absolute `https` URL with a
/// host and no embedded credentials.
///
/// Unlike a hand-typed account, a manifest arrives as data from outside the
/// running app, so a plaintext or scheme-less URL would silently downgrade
/// the credential-bearing request path. Gateways that legitimately need a
/// user-supplied host (`customBaseUrl`) are built-ins: their URL comes from
/// the account form, not from the data file.
fn validate_registration_base_url(base_url: &str) -> Result<(), String> {
    let parsed = Url::parse(base_url.trim())
        .map_err(|error| format!("base URL is not a valid absolute URL ({error})"))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "base URL must use https (found `{}`)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err("base URL has no host".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        // The base URL is persisted to SQLite, which must never hold secrets.
        return Err("base URL must not embed credentials".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    const OPENAI_MANIFEST: &str = r"
id: openai
version: 1
name: OpenAI
category: official
region: global
auth:
  - api_key
baseUrl: https://api.openai.com/v1
apiKeyHeader: Authorization
endpoints:
  models: /v1/models
  usage: /v1/usage
  quota: /v1/quota
network:
  timeout_ms: 10000
  followRedirects: false
capability:
  level: L4
  accountTypes: [api, usage]
  quotaUnits: [currency, token]
  targetWindows: [monthly, custom]
  priority: P0
";

    /// The complete registration contract accepts the OpenAI-shaped fixture.
    #[test]
    fn registration_validation_accepts_a_well_formed_manifest() {
        let manifest = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        assert_eq!(manifest.validate_for_registration(), Ok(()));
    }

    /// A declared level is clamped to what the declared endpoints can
    /// deliver: L4 demands quota + usage + reset, L3 a usage or balance
    /// endpoint, L2 a models endpoint. Without endpoints at all, only L1
    /// survives.
    #[test]
    fn capability_level_is_clamped_to_the_endpoint_reach() {
        let declared_l4 = |endpoints: &str| {
            let yaml = format!(
                "id: t\nversion: 1\nname: T\ncategory: official\nregion: global\nauth:\n  - api_key\nbaseUrl: https://t.example/v1\nendpoints:\n{endpoints}capability:\n  level: L4\n  accountTypes: [api]\n  quotaUnits: [token]\n  targetWindows: [monthly]\n"
            );
            ProviderManifest::from_yaml(&yaml)
                .expect("valid YAML")
                .effective_capability_level()
        };
        assert_eq!(
            declared_l4("  quota: /q\n  usage: /u\n  reset: /r\n").as_deref(),
            Some("L4"),
            "the full endpoint set supports L4"
        );
        assert_eq!(
            declared_l4("  usage: /u\n").as_deref(),
            Some("L3"),
            "usage alone caps at L3"
        );
        assert_eq!(
            declared_l4("  models: /m\n").as_deref(),
            Some("L2"),
            "models alone caps at L2"
        );
        assert_eq!(
            declared_l4("").as_deref(),
            Some("L1"),
            "no endpoints caps at L1"
        );
    }

    /// A manifest with no capability block derives nothing: absence of
    /// knowledge stays absence.
    #[test]
    fn capability_absence_stays_absence() {
        let yaml = "id: t\nversion: 1\nname: T\ncategory: official\nregion: global\nauth:\n  - api_key\nbaseUrl: https://t.example/v1\nendpoints:\n  quota: /q\n";
        let manifest = ProviderManifest::from_yaml(yaml).expect("valid YAML");
        assert_eq!(manifest.effective_capability_level(), None);
    }

    /// Every bundled manifest must clear the full registration contract —
    /// the tightened rules are worthless if the shipped set cannot.
    #[test]
    fn every_builtin_manifest_passes_registration_validation() {
        assert!(
            crate::providers::builtin::BUILTIN_MANIFESTS.len() >= 20,
            "the built-in set should be present, found {}",
            crate::providers::builtin::BUILTIN_MANIFESTS.len()
        );
        for (id, yaml) in crate::providers::builtin::BUILTIN_MANIFESTS {
            let manifest = ProviderManifest::from_yaml(yaml)
                .unwrap_or_else(|error| panic!("builtin {id} must parse: {error}"));
            assert_eq!(
                manifest.validate_for_registration(),
                Ok(()),
                "builtin {id} must pass registration validation"
            );
        }
    }

    /// Endpoint paths that are not honest relative paths are refused at the
    /// registration boundary, with the offending field named.
    #[test]
    fn registration_validation_rejects_malformed_endpoint_paths() {
        let base = OPENAI_MANIFEST;
        let cases: &[(&str, &str, &str)] = &[
            (
                "absolute-url",
                "https://evil.test/v1/usage",
                "relative path",
            ),
            ("protocol-relative", "//evil.test/usage", "relative path"),
            ("backslash", r"/v1\usage", "backslashes"),
            ("query", "/v1/usage?key=1", "query or fragment"),
            ("fragment", "/v1/usage#frag", "query or fragment"),
            ("traversal", "/v1/../admin", "traverse"),
        ];
        for (name, endpoint, expected) in cases {
            let yaml = base.replace("/v1/usage", endpoint);
            let manifest =
                ProviderManifest::from_yaml(&yaml).expect("endpoint text must still parse");
            let error = manifest
                .validate_for_registration()
                .expect_err(&format!("{name} must be rejected"));
            assert!(
                error.contains("endpoints.") && error.contains(expected),
                "{name}: unexpected reason `{error}`"
            );
        }
    }

    /// A header name with whitespace is refused; valid built-in style names
    /// stay accepted.
    #[test]
    fn registration_validation_rejects_bad_header_names() {
        let manifest = ProviderManifest::from_yaml(
            &OPENAI_MANIFEST.replace("apiKeyHeader: Authorization", "apiKeyHeader: Bad Header"),
        )
        .expect("valid YAML");
        let error = manifest
            .validate_for_registration()
            .expect_err("space-bearing header must be rejected");
        assert!(error.contains("apiKeyHeader"), "got `{error}`");
    }

    /// An unknown wire protocol is refused at registration, not silently
    /// registered to fail later.
    #[test]
    fn registration_validation_rejects_unknown_protocols() {
        let manifest = ProviderManifest::from_yaml(&OPENAI_MANIFEST.replace(
            "region: global",
            "region: global
apiFormat: soap",
        ))
        .expect("valid YAML");
        let error = manifest
            .validate_for_registration()
            .expect_err("unknown protocol must be rejected");
        assert!(error.contains("unsupported wire protocol"), "got `{error}`");
    }

    #[test]
    fn parse_openai_manifest() {
        let manifest = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        assert_eq!(manifest.id, "openai");
        assert_eq!(manifest.name, "OpenAI");
        assert_eq!(manifest.base_url, "https://api.openai.com/v1");
    }

    #[test]
    fn manifest_to_config_preserves_capabilities() {
        let manifest = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        let config = manifest.to_config();
        assert!(config.capabilities.api_key);
        assert!(config.capabilities.open_ai_compatible);
        assert!(config.capabilities.model_catalog);
        assert!(config.capabilities.usage);
        assert!(config.capabilities.quota);
    }

    #[test]
    fn network_timeout_ms_is_not_a_refresh_interval() {
        let manifest = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        let config = manifest.to_config();
        // `network.timeout_ms: 10000` is a request-timeout wish. It must not
        // leak into the refresh cadence, which stays the 300 s scheduler
        // default; a 10 s "refresh interval" was the historical bug.
        assert_eq!(config.default_refresh, Duration::from_secs(300));
    }

    #[test]
    fn manifest_without_network_keeps_the_default_refresh() {
        let yaml = r"
id: minimal-refresh
version: 1
name: Minimal Refresh Provider
auth:
  - api_key
baseUrl: https://example.com/v1
endpoints: {}
";
        let config = ProviderManifest::from_yaml(yaml)
            .expect("valid YAML")
            .to_config();
        assert_eq!(config.default_refresh, Duration::from_secs(300));
    }

    #[test]
    fn follow_redirects_true_is_reported_as_unsupported() {
        let yaml = r"
id: redirecting
version: 1
name: Redirecting Provider
auth:
  - api_key
baseUrl: https://example.com/v1
endpoints: {}
network:
  followRedirects: true
";
        let manifest = ProviderManifest::from_yaml(yaml).expect("valid YAML");
        let reason = manifest
            .unsupported_network_request()
            .expect("followRedirects: true must not be silently accepted");
        assert!(reason.contains("followRedirects"));

        let allowed = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        assert_eq!(allowed.unsupported_network_request(), None);
    }

    fn bounds_yaml(id: &str, name: &str, timeout_ms: u64, mapping_value: &str) -> String {
        format!(
            "\
id: {id}
version: 1
name: {name}
auth:
  - api_key
baseUrl: https://relay.example.com/v1
endpoints:
  models: /models
network:
  timeoutMs: {timeout_ms}
mapping:
  balance:
    value: \"{mapping_value}\"
"
        )
    }

    #[test]
    fn schema_bounds_accept_a_well_formed_manifest() {
        let manifest = ProviderManifest::from_yaml(&bounds_yaml(
            "acme-relay",
            "Acme Relay",
            15_000,
            "data.balance",
        ))
        .expect("valid YAML");
        assert_eq!(manifest.validate_schema_bounds(), Ok(()));
    }

    /// ids become part of provider ids and capability keys; they must stay
    /// lowercase, short, and hyphen-separated.
    #[test]
    fn schema_bounds_reject_malformed_ids() {
        for id in [
            "",
            "UPPER",
            "has_underscore",
            "has space",
            "-leading",
            "trailing-",
            &"a".repeat(65),
        ] {
            let manifest =
                ProviderManifest::from_yaml(&bounds_yaml(id, "Acme", 15_000, "data.balance"))
                    .expect("valid YAML");
            assert!(
                manifest.validate_schema_bounds().is_err(),
                "`{id}` must fail the id bound"
            );
        }
    }

    #[test]
    fn schema_bounds_reject_oversized_names() {
        let long_name = "n".repeat(65);
        let manifest =
            ProviderManifest::from_yaml(&bounds_yaml("acme", &long_name, 15_000, "data.balance"))
                .expect("valid YAML");
        assert!(manifest.validate_schema_bounds().is_err());
    }

    /// `timeoutMs` is metadata today, but a nonsense value (zero, or hours)
    /// signals a miswritten pack and must be caught at load, not deferred to
    /// some future consumer.
    #[test]
    fn schema_bounds_reject_out_of_range_timeouts() {
        for timeout_ms in [0, 500, 120_001] {
            let manifest = ProviderManifest::from_yaml(&bounds_yaml(
                "acme",
                "Acme",
                timeout_ms,
                "data.balance",
            ))
            .expect("valid YAML");
            assert!(
                manifest.validate_schema_bounds().is_err(),
                "timeoutMs {timeout_ms} must be rejected"
            );
        }
    }

    #[test]
    fn schema_bounds_reject_unusable_mapping_paths() {
        for mapping_value in ["", &"x".repeat(129), "has space"] {
            let manifest =
                ProviderManifest::from_yaml(&bounds_yaml("acme", "Acme", 15_000, mapping_value))
                    .expect("valid YAML");
            assert!(
                manifest.validate_schema_bounds().is_err(),
                "mapping `{mapping_value}` must be rejected"
            );
        }
    }

    #[test]
    fn schema_version_defaults_to_one_and_future_versions_are_rejected() {
        let manifest = ProviderManifest::from_yaml(OPENAI_MANIFEST).expect("valid YAML");
        assert_eq!(manifest.schema_version, MANIFEST_SCHEMA_VERSION);
        assert_eq!(manifest.validate_schema_bounds(), Ok(()));

        let future = OPENAI_MANIFEST.replace(
            "id: openai",
            "schemaVersion: 2
id: openai",
        );
        let manifest = ProviderManifest::from_yaml(&future).expect("valid YAML");
        let error = manifest
            .validate_schema_bounds()
            .expect_err("a newer schema must not be parsed with old semantics");
        assert!(
            error.contains("unsupported schemaVersion 2"),
            "got `{error}`"
        );
    }

    #[test]
    fn auth_must_name_the_one_executable_flow() {
        for auth in ["auth: [oauth]", "auth: []", "auth: [api_key, oauth]"] {
            let yaml = OPENAI_MANIFEST.replace(
                "auth:
  - api_key",
                auth,
            );
            let manifest = ProviderManifest::from_yaml(&yaml).expect("valid YAML");
            let error = manifest
                .validate_schema_bounds()
                .expect_err("unimplemented auth flows must be refused");
            assert!(
                error.contains("auth") || error.contains("unsupported auth method"),
                "unexpected reason for `{auth}`: `{error}`"
            );
        }
    }

    #[test]
    fn last_verified_at_accepts_iso_dates_only_and_never_the_future() {
        let with_date = OPENAI_MANIFEST.replace(
            "  priority: P0",
            "  priority: P0
  lastVerifiedAt: 2026-11-16",
        );
        let manifest = ProviderManifest::from_yaml(&with_date).expect("valid YAML");
        assert_eq!(manifest.validate_schema_bounds(), Ok(()));

        for bad in ["2026/11/16", "16-11-2026", "2099-01-01"] {
            let yaml = OPENAI_MANIFEST.replace(
                "  priority: P0",
                &format!(
                    "  priority: P0
  lastVerifiedAt: {bad}"
                ),
            );
            let manifest = ProviderManifest::from_yaml(&yaml).expect("valid YAML");
            assert!(
                manifest.validate_schema_bounds().is_err(),
                "`{bad}` must be rejected"
            );
        }
    }

    #[test]
    fn mapping_bounds_reject_deep_paths_unknown_units_and_oversized_metrics() {
        let deep = bounds_yaml("acme", "Acme", 15_000, "a.b.c.d.e.f.g.h.i");
        let manifest = ProviderManifest::from_yaml(&deep).expect("valid YAML");
        let error = manifest
            .validate_schema_bounds()
            .expect_err("nine path segments exceed the bound");
        assert!(error.contains("dot-path segments"), "got `{error}`");

        let unknown_unit = "schemaVersion: 1
id: unit-pack
version: 1
name: Unit Pack
auth: [api_key]
baseUrl: https://unit.test/v1
endpoints:
  usage: /usage
mapping:
  usage:
    value: data.used
    unit: kilowatt_hour
";
        let manifest = ProviderManifest::from_yaml(unknown_unit).expect("valid YAML");
        let error = manifest
            .validate_schema_bounds()
            .expect_err("an unknown unit would silently drop every metric");
        assert!(
            error.contains("not a supported quota unit"),
            "got `{error}`"
        );

        let mut metrics = String::new();
        for index in 0..17 {
            let _ = writeln!(
                metrics,
                "    - value: data.m{index}
      name: M{index}"
            );
        }
        let too_many = format!(
            "schemaVersion: 1
id: many
version: 1
name: Many
auth: [api_key]
baseUrl: https://many.test/v1
endpoints:
  usage: /usage
mapping:
  usage:
    value: data.used
  metrics:
{metrics}"
        );
        let manifest = ProviderManifest::from_yaml(&too_many).expect("valid YAML");
        let error = manifest
            .validate_schema_bounds()
            .expect_err("the metrics list must stay bounded");
        assert!(error.contains("at most 16 entries"), "got `{error}`");
    }

    /// Embedded manifests are authored alongside the validator; if one stops
    /// passing, that is a build-time bug, not a skip.
    #[test]
    fn embedded_manifests_pass_the_schema_bounds() {
        for (id, yaml) in crate::providers::builtin::BUILTIN_MANIFESTS {
            let manifest = ProviderManifest::from_yaml(yaml).expect("embedded manifest parses");
            assert!(
                manifest.validate_schema_bounds().is_ok(),
                "embedded manifest `{id}` fails schema bounds"
            );
        }
    }

    #[test]
    fn manifest_without_optional_endpoints() {
        let yaml = r"
id: minimal
version: 1
name: Minimal Provider
auth:
  - api_key
baseUrl: https://example.com/v1
endpoints: {}
";
        let manifest = ProviderManifest::from_yaml(yaml).expect("valid YAML");
        let config = manifest.to_config();
        assert!(!config.capabilities.model_catalog);
        assert!(!config.capabilities.balance);
        assert!(!config.capabilities.usage);
        assert!(!config.capabilities.quota);
    }

    #[test]
    fn invalid_yaml_is_rejected() {
        let result = ProviderManifest::from_yaml("invalid: [yaml");
        assert!(result.is_err());
    }

    const RESET_MANIFEST: &str = r"
id: reset-fixture
version: 1
name: Reset Fixture
auth:
  - api_key
baseUrl: https://reset.example/v1
endpoints:
  usage: /usage
  reset: /reset
mapping:
  usage:
    value: data.used
    unit: token
  reset:
    value: data.reset_at
    timestampFormat: unix_seconds
    windowId: data.metric_id
";

    /// A declared reset mapping parses, passes validation, and rides the
    /// domain config so the adapter actually requests the endpoint.
    #[test]
    fn reset_mapping_parses_and_rides_the_config() {
        let manifest = ProviderManifest::from_yaml(RESET_MANIFEST).expect("valid YAML");
        assert_eq!(manifest.validate_for_registration(), Ok(()));
        let config = manifest.to_config();
        let reset = config
            .field_mappings
            .as_ref()
            .and_then(|mappings| mappings.reset.as_ref())
            .expect("reset mapping");
        assert_eq!(reset.value, "data.reset_at");
        assert_eq!(reset.timestamp_format.as_deref(), Some("unix_seconds"));
        assert_eq!(reset.window_id.as_deref(), Some("data.metric_id"));
        assert_eq!(config.reset_endpoint.as_deref(), Some("/reset"));
    }

    /// An undeclared timestamp format is a load-time error, not a runtime
    /// guessing game about the value's magnitude.
    #[test]
    fn reset_mapping_rejects_undeclared_timestamp_formats() {
        for format in ["epoch", "timestamp", "RFC3339"] {
            let yaml = RESET_MANIFEST.replace("unix_seconds", format);
            let manifest = ProviderManifest::from_yaml(&yaml).expect("valid YAML");
            let error = manifest
                .validate_schema_bounds()
                .expect_err("undeclared format must be rejected");
            assert!(
                error.contains("mapping.reset.timestampFormat"),
                "`{format}`: unexpected reason `{error}`"
            );
        }
    }

    /// An empty reset value path fails the same structural bounds as the
    /// other mappings.
    #[test]
    fn reset_mapping_rejects_unusable_value_paths() {
        for value in ["", "has space", &"x".repeat(129)] {
            let yaml = RESET_MANIFEST.replace("data.reset_at", value);
            let manifest = ProviderManifest::from_yaml(&yaml).expect("valid YAML");
            assert!(
                manifest.validate_schema_bounds().is_err(),
                "reset value `{value}` must fail the bounds"
            );
        }
    }
}
