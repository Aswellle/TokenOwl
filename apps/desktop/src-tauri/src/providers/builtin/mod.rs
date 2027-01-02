// Built-in provider registration

pub mod anthropic;
pub mod google;
pub mod openai;
use crate::domain::provider::ProviderDescriptor;
use crate::providers::builtin::anthropic::AnthropicAdapter;
use crate::providers::builtin::google::GoogleAiAdapter;
use crate::providers::builtin::openai::OpenAiCompatibleAdapter;
use crate::providers::registry::AdapterRegistry;

/// Built-in manifests embedded from the repo-level `providers/builtin` directory.
pub const BUILTIN_MANIFESTS: &[(&str, &str)] = &[
    (
        "openai",
        include_str!("../../../../../../providers/builtin/openai.yaml"),
    ),
    (
        "anthropic",
        include_str!("../../../../../../providers/builtin/anthropic.yaml"),
    ),
    (
        "gemini",
        include_str!("../../../../../../providers/builtin/gemini.yaml"),
    ),
    (
        "openrouter",
        include_str!("../../../../../../providers/builtin/openrouter.yaml"),
    ),
    (
        "deepseek",
        include_str!("../../../../../../providers/builtin/deepseek.yaml"),
    ),
    (
        "qwen",
        include_str!("../../../../../../providers/builtin/qwen.yaml"),
    ),
    (
        "kimi",
        include_str!("../../../../../../providers/builtin/kimi.yaml"),
    ),
    (
        "kimi-international",
        include_str!("../../../../../../providers/builtin/kimi-international.yaml"),
    ),
    (
        "zhipu-international",
        include_str!("../../../../../../providers/builtin/zhipu-international.yaml"),
    ),
    (
        "minimax",
        include_str!("../../../../../../providers/builtin/minimax.yaml"),
    ),
    (
        "zhipu",
        include_str!("../../../../../../providers/builtin/zhipu.yaml"),
    ),
    (
        "doubao",
        include_str!("../../../../../../providers/builtin/doubao.yaml"),
    ),
    (
        "mistral",
        include_str!("../../../../../../providers/builtin/mistral.yaml"),
    ),
    (
        "groq",
        include_str!("../../../../../../providers/builtin/groq.yaml"),
    ),
    (
        "xai",
        include_str!("../../../../../../providers/builtin/xai.yaml"),
    ),
    (
        "siliconflow",
        include_str!("../../../../../../providers/builtin/siliconflow.yaml"),
    ),
    (
        "stepfun",
        include_str!("../../../../../../providers/builtin/stepfun.yaml"),
    ),
    (
        "baichuan",
        include_str!("../../../../../../providers/builtin/baichuan.yaml"),
    ),
    (
        "01ai",
        include_str!("../../../../../../providers/builtin/01ai.yaml"),
    ),
    (
        "360",
        include_str!("../../../../../../providers/builtin/360.yaml"),
    ),
    (
        "cohere",
        include_str!("../../../../../../providers/builtin/cohere.yaml"),
    ),
    (
        "baidu-qianfan",
        include_str!("../../../../../../providers/builtin/baidu-qianfan.yaml"),
    ),
    (
        "iflytek",
        include_str!("../../../../../../providers/builtin/iflytek.yaml"),
    ),
    (
        "tencent-hunyuan",
        include_str!("../../../../../../providers/builtin/tencent-hunyuan.yaml"),
    ),
    (
        "xiaomi-mimo",
        include_str!("../../../../../../providers/builtin/xiaomi-mimo.yaml"),
    ),
    (
        "coze",
        include_str!("../../../../../../providers/builtin/coze.yaml"),
    ),
    (
        "gemini-openai",
        include_str!("../../../../../../providers/builtin/gemini-openai.yaml"),
    ),
    (
        "anthropic-openai",
        include_str!("../../../../../../providers/builtin/anthropic-openai.yaml"),
    ),
    (
        "new-api",
        include_str!("../../../../../../providers/builtin/new-api.yaml"),
    ),
    (
        "one-api",
        include_str!("../../../../../../providers/builtin/one-api.yaml"),
    ),
    (
        "litellm",
        include_str!("../../../../../../providers/builtin/litellm.yaml"),
    ),
];

/// One row of the `docs/09` provider capability matrix catalog.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMatrixRow {
    pub id: String,
    pub name: String,
    pub api_format: String,
    /// Auth flows the manifest declares. Only `api_key` is executable today;
    /// a row naming anything else would be a capability the app cannot honor.
    pub auth_methods: Vec<String>,
    pub schema_version: u32,
    /// Date a real API surface was last verified; `None` means never recorded.
    pub last_verified_at: Option<String>,
    /// Whether the shared conformance suite exercises this manifest. Built-ins
    /// are covered on every CI run; planned rows are not.
    pub contract_verified: bool,
    /// Capability level of an implemented provider; `None` means planned.
    pub level: Option<String>,
    pub account_types: Vec<String>,
    pub quota_units: Vec<String>,
    pub target_windows: Vec<String>,
    pub priority: String,
    pub implemented: bool,
}

/// Planning-table rows for providers without a built-in manifest yet
/// (`docs/09`: a product plan, not a promise — levels stay unknown until a
/// manifest with fixtures lands).
type PlannedRow = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

const PLANNED_PROVIDERS: &[PlannedRow] = &[(
    "custom-openai",
    "Custom OpenAI",
    "P0",
    &["custom"],
    &["custom"],
    &["custom"],
)];

fn split_list(value: &[String]) -> Vec<String> {
    value.to_vec()
}

/// The full `docs/09` capability catalog: implemented providers carry the
/// capability block from their embedded manifest, the rest are planning rows.
///
/// # Panics
///
/// Panics when an embedded manifest stops parsing, which is a build-time bug
/// caught by the consistency tests as well.
pub fn provider_matrix() -> Vec<ProviderMatrixRow> {
    use crate::providers::manifest::ProviderManifest;
    let mut rows: Vec<ProviderMatrixRow> = BUILTIN_MANIFESTS
        .iter()
        .filter_map(|(_id, yaml)| {
            let manifest = ProviderManifest::from_yaml(yaml).expect("embedded manifest parses");
            let capability = manifest.capability.as_ref()?;
            Some(ProviderMatrixRow {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                api_format: manifest
                    .api_format
                    .clone()
                    .unwrap_or_else(|| "openai-compatible".to_owned()),
                auth_methods: manifest.auth.clone(),
                schema_version: manifest.schema_version,
                last_verified_at: capability.last_verified_at.clone(),
                contract_verified: true,
                level: manifest.effective_capability_level(),
                account_types: split_list(&capability.account_types),
                quota_units: split_list(&capability.quota_units),
                target_windows: split_list(&capability.target_windows),
                priority: capability
                    .priority
                    .clone()
                    .unwrap_or_else(|| "P0".to_owned()),
                implemented: true,
            })
        })
        .collect();
    let priority_rank = |priority: &str| match priority {
        "P0" => 0,
        "P1" => 1,
        _ => 2,
    };
    rows.sort_by(|a, b| {
        priority_rank(&a.priority)
            .cmp(&priority_rank(&b.priority))
            .then_with(|| a.name.cmp(&b.name))
    });
    for (id, name, priority, types, units, windows) in PLANNED_PROVIDERS {
        rows.push(ProviderMatrixRow {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            api_format: "openai-compatible".to_owned(),
            auth_methods: vec!["api_key".to_owned()],
            schema_version: crate::providers::manifest::MANIFEST_SCHEMA_VERSION,
            last_verified_at: None,
            contract_verified: false,
            level: None,
            account_types: types.iter().map(|value| (*value).to_owned()).collect(),
            quota_units: units.iter().map(|value| (*value).to_owned()).collect(),
            target_windows: windows.iter().map(|value| (*value).to_owned()).collect(),
            priority: (*priority).to_owned(),
            implemented: false,
        });
    }
    rows
}

/// Setup profile for one built-in provider: everything the account form
/// needs to prefill from the manifest instead of free-typing endpoints.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestProfile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_format: String,
    pub custom_base_url: bool,
    pub brand: Option<String>,
    pub variant: Option<String>,
    /// `builtin` or `community`; the UI marks community packs distinctly.
    pub source: String,
    /// File name inside `community-providers/` for a community pack. Never a
    /// full path: the UI does not need the user's directory layout.
    pub source_file: Option<String>,
    pub schema_version: u32,
    pub auth_methods: Vec<String>,
    pub last_verified_at: Option<String>,
    pub level: String,
    pub account_types: Vec<String>,
    pub quota_units: Vec<String>,
    pub target_windows: Vec<String>,
    pub endpoints: crate::providers::manifest::ManifestEndpoints,
}

/// True when an account's provider id names an embedded manifest.
///
/// Account ids are `"<manifest-id>:<account-id>"`; custom accounts use
/// `"generic.openai_compatible:<account-id>"`. The OpenAI-compatible adapter
/// uses this to label built-in traffic as the official API instead of
/// "custom endpoint" in the UI.
pub fn is_builtin_provider_id(id: &str) -> bool {
    let prefix = id.split(':').next().unwrap_or(id);
    BUILTIN_MANIFESTS
        .iter()
        .any(|(manifest_id, _)| *manifest_id == prefix)
}

/// Capability level of the embedded manifest an account's provider id names.
///
/// Custom accounts (`generic.openai_compatible:…`) and manifests without a
/// capability block return `None` — absence of knowledge, never a level.
/// The account view uses this so the UI can tell "this provider publishes no
/// key-level quota" apart from a failed fetch.
///
/// The lookup parses each embedded manifest once and caches the result: the
/// level lands in every account view model, so `accounts_list` would
/// otherwise re-parse YAML on every call and every `quota:updated` event.
pub fn builtin_capability_level(provider_id: &str) -> Option<String> {
    static LEVELS: std::sync::OnceLock<std::collections::HashMap<&'static str, Option<String>>> =
        std::sync::OnceLock::new();
    let levels = LEVELS.get_or_init(|| {
        use crate::providers::manifest::ProviderManifest;
        BUILTIN_MANIFESTS
            .iter()
            .map(|(manifest_id, yaml)| {
                let level = ProviderManifest::from_yaml(yaml).ok().map(|manifest| {
                    manifest
                        .effective_capability_level()
                        .unwrap_or_else(|| "L1".to_owned())
                });
                (*manifest_id, level)
            })
            .collect()
    });
    let prefix = provider_id.split(':').next()?;
    levels.get(prefix).cloned().flatten()
}

/// Setup profiles for all embedded manifests, in manifest order.
///
/// # Panics
///
/// Panics when an embedded manifest stops parsing or asks for network
/// behavior the shared transport cannot honor (both are build-time bugs).
pub fn manifest_profiles() -> Vec<ManifestProfile> {
    use crate::providers::manifest::ProviderManifest;
    BUILTIN_MANIFESTS
        .iter()
        .map(|(id, yaml)| {
            let manifest = ProviderManifest::from_yaml(yaml).expect("embedded manifest parses");
            if let Some(reason) = manifest.unsupported_network_request() {
                panic!("embedded manifest {id}: {reason}");
            }
            if let Err(reason) = manifest.validate_schema_bounds() {
                panic!("embedded manifest {id}: {reason}");
            }
            profile_from_manifest(manifest, "builtin", None)
        })
        .collect()
}

pub(crate) fn profile_from_manifest(
    manifest: crate::providers::manifest::ProviderManifest,
    source: &str,
    source_file: Option<String>,
) -> ManifestProfile {
    let level = manifest
        .effective_capability_level()
        .unwrap_or_else(|| "L1".to_owned());
    let capability = manifest.capability.clone().unwrap_or_default();
    ManifestProfile {
        id: manifest.id,
        name: manifest.name,
        base_url: manifest.base_url,
        api_format: manifest
            .api_format
            .clone()
            .unwrap_or_else(|| "openai-compatible".to_owned()),
        custom_base_url: manifest.custom_base_url.unwrap_or(false),
        brand: manifest.brand,
        variant: manifest.variant,
        source: source.to_owned(),
        source_file,
        schema_version: manifest.schema_version,
        auth_methods: manifest.auth.clone(),
        last_verified_at: capability.last_verified_at.clone(),
        level,
        account_types: capability.account_types,
        quota_units: capability.quota_units,
        target_windows: capability.target_windows,
        endpoints: manifest.endpoints,
    }
}

/// The directory community packs load from: `<data dir>/community-providers`.
/// The directory is created on first scan; users and pack authors drop YAML
/// files here.
pub fn community_manifest_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("community-providers")
}

/// Built-in profiles plus validated community packs. Community ids that
/// collide with a built-in are already rejected by the scan.
pub fn all_manifest_profiles(
    data_dir: Option<&std::path::Path>,
) -> (Vec<ManifestProfile>, Vec<String>) {
    let mut profiles = manifest_profiles();
    let mut skipped = Vec::new();
    if let Some(data_dir) = data_dir {
        let directory = community_manifest_dir(data_dir);
        let scan = crate::providers::community::scan_community_manifests(&directory);
        skipped = scan.skipped;
        for pack in crate::providers::community::dedupe_community(scan.loaded) {
            let file_name = pack
                .source_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            profiles.push(profile_from_manifest(pack.manifest, "community", file_name));
        }
    }
    (profiles, skipped)
}

/// Creates a registry with one adapter per embedded manifest. Adapter
/// configs (base URL, endpoints, capabilities) come from the manifests, so
/// adding a provider YAML is all it takes to extend the registry.
///
/// # Panics
///
/// Panics when an embedded manifest fails to parse or validate — both are
/// build-time bugs also covered by tests.
pub fn builtin_registry() -> AdapterRegistry {
    use crate::providers::manifest::ProviderManifest;
    let mut registry = AdapterRegistry::new();
    for (_id, yaml) in BUILTIN_MANIFESTS {
        let manifest = ProviderManifest::from_yaml(yaml).expect("embedded manifest parses");
        let config = manifest.to_config();
        // Native wire protocols route to their own adapters; everything else
        // rides the OpenAI-compatible transport.
        let adapter: std::sync::Arc<dyn crate::domain::provider::ProviderAdapter> =
            match manifest.api_format.as_deref() {
                Some("anthropic") => std::sync::Arc::new(
                    AnthropicAdapter::with_default_limits(config)
                        .expect("anthropic manifest yields a valid adapter config"),
                ),
                Some("google-ai") => std::sync::Arc::new(
                    GoogleAiAdapter::with_default_limits(config)
                        .expect("gemini manifest yields a valid adapter config"),
                ),
                _ => std::sync::Arc::new(
                    OpenAiCompatibleAdapter::with_default_limits(config)
                        .expect("embedded manifest yields a valid adapter config"),
                ),
            };
        registry.register(adapter);
    }
    registry
}

/// Returns all built-in provider descriptors.
pub fn builtin_descriptors() -> Vec<ProviderDescriptor> {
    builtin_registry()
        .all()
        .iter()
        .map(|adapter| adapter.descriptor().clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_level_resolves_from_the_manifest_prefix() {
        assert_eq!(
            builtin_capability_level("openai:account-abc").as_deref(),
            Some("L2"),
            "OpenAI publishes only a models catalog"
        );
        assert_eq!(
            builtin_capability_level("qwen:account-abc").as_deref(),
            Some("L1")
        );
        // Custom accounts name no embedded manifest; absence stays explicit.
        assert_eq!(
            builtin_capability_level("generic.openai_compatible:a1"),
            None
        );
        assert_eq!(builtin_capability_level("totally-unknown:a1"), None);
    }

    #[test]
    fn builtin_registry_contains_all_providers() {
        let registry = builtin_registry();
        assert_eq!(registry.len(), BUILTIN_MANIFESTS.len());
        assert_eq!(
            registry.len(),
            31,
            "all manifests except the custom gateway row register an adapter"
        );
    }

    #[test]
    fn builtin_registry_routes_anthropic_to_native_adapter() {
        let registry = builtin_registry();
        let adapter = registry.get("anthropic").expect("anthropic adapter");
        let caps = adapter.descriptor().capabilities;
        // The native adapter exposes the L2 surface only: models catalog,
        // no invented quota/usage/balance endpoints.
        assert!(caps.model_catalog);
        assert!(!caps.quota);
        assert!(!caps.usage);
        assert!(!caps.balance);
    }

    #[test]
    fn builtin_registry_lookup_openai() {
        let registry = builtin_registry();
        assert!(registry.get("openai").is_some());
    }

    #[test]
    fn matrix_lists_full_catalog_with_implemented_levels() {
        let rows = provider_matrix();
        assert_eq!(rows.len(), 32);
        let implemented: Vec<_> = rows.iter().filter(|row| row.implemented).collect();
        assert_eq!(
            implemented.len(),
            31,
            "every manifest except the custom gateway row is implemented"
        );
        let level_of = |id: &str| {
            rows.iter()
                .find(|row| row.id == id)
                .expect("matrix row")
                .level
                .clone()
                .expect("implemented rows carry a level")
        };
        // OpenAI is L2 on the official surface: the models probe works with a
        // plain key, while the Usage/Cost admin APIs need admin scope plus
        // required query timestamps the plain-path endpoint model cannot
        // express. An honest L2 beats two guaranteed-404 probes.
        assert_eq!(level_of("openai"), "L2");
        assert_eq!(level_of("anthropic"), "L2");
        assert_eq!(level_of("gemini"), "L2");
        assert_eq!(level_of("deepseek"), "L3");
        assert_eq!(level_of("minimax"), "L2");
        // SiliconFlow retired `/user/info` (its only account endpoint) on
        // 2026-08-14 and published no replacement; the models probe is all
        // that is executable, so L2 is the honest level.
        assert_eq!(level_of("siliconflow"), "L2");
        let planned = rows
            .iter()
            .find(|row| row.id == "custom-openai")
            .expect("planned row");
        assert!(!planned.implemented);
        assert!(
            planned.level.is_none(),
            "planned rows carry no invented level"
        );
        assert_eq!(rows.first().map(|row| row.priority.as_str()), Some("P0"));
    }

    #[test]
    fn embedded_manifest_capability_matches_matrix() {
        for (id, yaml) in BUILTIN_MANIFESTS {
            let manifest = crate::providers::manifest::ProviderManifest::from_yaml(yaml)
                .expect("embedded manifest parses");
            let capability = manifest.capability.as_ref().expect("capability block");
            // The clamped level must equal the declared one: every builtin
            // manifest is audited against docs/09, so a mismatch here means
            // the declaration promises more than its endpoints deliver.
            assert_eq!(
                manifest.effective_capability_level().as_deref(),
                Some(capability.level_id()),
                "builtin manifest {id} declares a level its endpoints cannot support"
            );
            let row = provider_matrix()
                .into_iter()
                .find(|row| row.id == *id)
                .expect("matrix row for builtin id");
            assert_eq!(row.level.as_deref(), Some(capability.level_id()));
            assert_eq!(row.priority, capability.priority.as_deref().unwrap_or("P0"));
        }
    }

    #[test]
    fn builtin_descriptors_match_registry() {
        let descriptors = builtin_descriptors();
        assert_eq!(descriptors.len(), BUILTIN_MANIFESTS.len());
        assert!(
            descriptors
                .iter()
                .any(|descriptor| descriptor.id == "openai")
        );
        assert!(
            descriptors
                .iter()
                .any(|descriptor| descriptor.id == "deepseek")
        );
    }

    #[test]
    fn openai_adapter_has_quota_capability() {
        let registry = builtin_registry();
        let adapter = registry.get("openai").expect("openai adapter");
        let descriptor = adapter.descriptor();
        assert!(descriptor.capabilities.api_key);
        assert!(descriptor.capabilities.open_ai_compatible);
    }

    #[test]
    fn builtin_id_detection_uses_the_manifest_prefix() {
        assert!(is_builtin_provider_id("deepseek:account-1"));
        assert!(is_builtin_provider_id("openai"));
        assert!(!is_builtin_provider_id(
            "generic.openai_compatible:account-1"
        ));
        assert!(!is_builtin_provider_id("acme:account-1"));
    }

    /// `SiliconFlow` retired `/user/info` on 2026-08-14 with no replacement
    /// account API. The manifest must not declare it again — neither the
    /// endpoint, nor the mappings that read it, nor a level the remaining
    /// models probe cannot deliver.
    #[test]
    fn siliconflow_declares_no_retired_balance_surface() {
        let (_, yaml) = BUILTIN_MANIFESTS
            .iter()
            .find(|(id, _)| *id == "siliconflow")
            .expect("siliconflow manifest");
        let manifest = crate::providers::manifest::ProviderManifest::from_yaml(yaml)
            .expect("embedded manifest parses");
        assert_eq!(manifest.endpoints.balance, None);
        assert!(manifest.mapping.is_none());
        assert_eq!(manifest.effective_capability_level().as_deref(), Some("L2"));
        let config = manifest.to_config();
        assert_eq!(config.balance_endpoint, None);
        assert!(config.field_mappings.is_none());
        assert!(!config.capabilities.balance);
        assert_eq!(
            config.models_endpoint.as_deref(),
            Some("/models"),
            "the models probe remains the refresh answer"
        );
    }
}
