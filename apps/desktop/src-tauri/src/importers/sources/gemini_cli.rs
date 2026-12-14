//! Gemini CLI / Antigravity CLI reader.
//!
//! The settings file only tells us which authentication mode is selected and
//! which model is in use. The API key is read from the process environment
//! (`GEMINI_API_KEY` / `GOOGLE_API_KEY`) — never from `.env` files, shell
//! profiles, or scripts. When the environment does not carry a key, the
//! candidate is shown as missing its credential instead of being dropped.

use super::{
    AgentConfigSource, clean_label, clean_models, fingerprint_file, fingerprint_parts, read_text,
};
use crate::credentials::CredentialValue;
use crate::importers::model::{
    CandidateStatus, CredentialState, RawCandidate, SourceRead, SourceState, WireProtocol, codes,
};
use crate::importers::normalize::normalize_base_url;
use crate::importers::paths::PathResolver;
use serde_json::Value;
use std::path::Path;

pub const SOURCE_ID: &str = "gemini-cli";
const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

pub struct GeminiCliSource;

impl AgentConfigSource for GeminiCliSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    fn read(&self, paths: &PathResolver) -> SourceRead {
        let env = EnvValues::from_process();
        if let Some(path) = paths.gemini_cli_settings().filter(|path| path.is_file()) {
            return read_settings(&path, Flavor::Cli, env);
        }
        if let Some(path) = paths.gemini_settings().filter(|path| path.is_file()) {
            return read_settings(&path, Flavor::Antigravity, env);
        }
        SourceRead::not_found()
    }
}

#[derive(Debug, Clone, Copy)]
enum Flavor {
    Cli,
    Antigravity,
}

impl Flavor {
    fn display_name(self) -> &'static str {
        match self {
            Self::Cli => "Gemini CLI",
            Self::Antigravity => "Antigravity CLI",
        }
    }

    fn agent_kind(self) -> &'static str {
        match self {
            Self::Cli => "gemini-cli",
            Self::Antigravity => "antigravity",
        }
    }

    fn source_tag(self) -> &'static str {
        match self {
            Self::Cli => "gemini-cli:settings",
            Self::Antigravity => "gemini-cli:antigravity",
        }
    }
}

/// Explicit environment values. The key stays in [`CredentialValue`], which
/// is neither printable nor serializable.
struct EnvValues {
    key: Option<CredentialValue>,
    base_url: Option<String>,
}

impl EnvValues {
    fn from_process() -> Self {
        let key = env_nonempty("GEMINI_API_KEY")
            .or_else(|| env_nonempty("GOOGLE_API_KEY"))
            .map(CredentialValue::new);
        let base_url =
            env_nonempty("GOOGLE_GEMINI_BASE_URL").or_else(|| env_nonempty("GEMINI_BASE_URL"));
        Self { key, base_url }
    }

    #[cfg(test)]
    fn none() -> Self {
        Self {
            key: None,
            base_url: None,
        }
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[allow(clippy::too_many_lines, clippy::single_match_else)]
fn read_settings(path: &Path, flavor: Flavor, env: EnvValues) -> SourceRead {
    let text = match read_text(Some(path)) {
        Ok(text) => text,
        Err(error) => return error.into_source_read(),
    };
    let Ok(value) =
        jsonc_parser::parse_to_serde_value::<Value>(&text, &jsonc_parser::ParseOptions::default())
    else {
        return SourceRead::error(codes::SOURCE_PARSE_FAILED);
    };
    let Some(root) = value.as_object() else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };

    let selected_type = root
        .get("security")
        .and_then(|security| security.get("auth"))
        .and_then(|auth| {
            auth.get("selectedType")
                .or_else(|| auth.get("selectedAuthType"))
        })
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let provider = root
        .get("modelProvider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let oauth_only = selected_type.contains("oauth")
        || selected_type.contains("login")
        || selected_type.contains("personal")
        || selected_type.contains("sso")
        || provider.contains("oauth");
    let vertex = selected_type.contains("vertex") || provider.contains("vertex");
    let unrecognized_type = !selected_type.is_empty()
        && !oauth_only
        && !vertex
        && !selected_type.contains("api")
        && !selected_type.contains("key");
    let unsupported_provider =
        !provider.is_empty() && !provider.contains("gemini") && !provider.contains("google");
    let key_present = env.key.is_some();
    let base_url = if oauth_only {
        String::new()
    } else {
        env.base_url
            .clone()
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
    };
    let fingerprint = fingerprint_parts(&[
        &fingerprint_file(Some(path), flavor.source_tag()),
        flavor.source_tag(),
        &selected_type,
        &provider,
        if key_present {
            "key-present"
        } else {
            "key-absent"
        },
        &base_url,
    ]);
    let source_ref = format!("{}:{}", flavor.source_tag(), model_name(root));

    let mut candidate = RawCandidate {
        source_id: SOURCE_ID,
        source_ref,
        agent_kind: flavor.agent_kind(),
        display_name: clean_label(flavor.display_name()).unwrap_or_else(|| "Gemini CLI".to_owned()),
        base_url,
        protocol: WireProtocol::GoogleAi,
        agent_wire_mode: Some("gemini".to_owned()),
        api_key_header: Some("x-goog-api-key".to_owned()),
        credential: if oauth_only { None } else { env.key },
        credential_state: if oauth_only {
            CredentialState::NotApplicable
        } else if key_present {
            CredentialState::Present
        } else {
            CredentialState::Missing
        },
        models: clean_models(models_from_settings(root)),
        unsupported_fields: Vec::new(),
        warnings: Vec::new(),
        status_hint: None,
        reason_code: None,
        source_fingerprint: fingerprint,
    };

    if oauth_only {
        candidate.status_hint = Some(CandidateStatus::OauthOnly);
        candidate.reason_code = Some(codes::SUBSCRIPTION_ONLY);
        return SourceRead {
            state: SourceState::Ready,
            candidates: vec![candidate],
            ..SourceRead::default()
        };
    }
    if vertex {
        candidate.status_hint = Some(CandidateStatus::Unsupported);
        candidate.reason_code = Some(codes::PROTOCOL_UNSUPPORTED);
    } else if unrecognized_type || unsupported_provider {
        candidate.status_hint = Some(CandidateStatus::Unsupported);
        candidate.reason_code = Some(codes::SOURCE_SCHEMA_UNSUPPORTED);
    } else {
        match normalize_base_url(&candidate.base_url) {
            Ok(endpoint) => {
                if endpoint.loopback {
                    candidate.status_hint = Some(CandidateStatus::RequiresReview);
                    candidate.reason_code = Some(codes::LOCAL_PROXY_ENDPOINT);
                }
            }
            Err(_) => {
                candidate.status_hint = Some(CandidateStatus::Unsupported);
                candidate.reason_code = Some(codes::ENDPOINT_UNSUPPORTED);
            }
        }
    }
    if candidate.credential.is_none() && candidate.status_hint.is_none() {
        candidate.status_hint = Some(CandidateStatus::MissingCredential);
        candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
    }
    SourceRead {
        state: SourceState::Ready,
        candidates: vec![candidate],
        ..SourceRead::default()
    }
}

fn model_name(root: &serde_json::Map<String, Value>) -> String {
    models_from_settings(root)
        .into_iter()
        .next()
        .unwrap_or_else(|| "current".to_owned())
}

fn models_from_settings(root: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut models = Vec::new();
    if let Some(model) = root.get("model") {
        if let Some(model) = model.as_str() {
            models.push(model.to_owned());
        } else if let Some(name) = model.get("name").and_then(Value::as_str) {
            models.push(name.to_owned());
        }
    }
    for key in ["selectedModel", "recommendedModel"] {
        if let Some(model) = root.get(key).and_then(Value::as_str) {
            models.push(model.to_owned());
        }
    }
    if let Some(model) = root
        .get("security")
        .and_then(|security| security.get("auth"))
        .and_then(|auth| auth.get("selectedModel"))
        .and_then(Value::as_str)
    {
        models.push(model.to_owned());
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-gemini-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".gemini").join("antigravity-cli")).expect("dir");
        dir
    }

    fn resolver(home: &std::path::Path) -> PathResolver {
        PathResolver::new(
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
        )
    }

    fn write_cli_settings(home: &std::path::Path, text: &str) -> PathBuf {
        let path = home.join(".gemini").join("settings.json");
        std::fs::write(&path, text).expect("settings");
        path
    }

    #[test]
    fn jsonc_settings_and_the_environment_key_become_a_candidate() {
        let home = temp_home("api");
        let path = write_cli_settings(
            &home,
            "\u{feff}{\n // comment\n \"security\": {\"auth\": {\"selectedType\": \"gemini-api-key\"}},\n \"model\": {\"name\": \"gemini-2.5-pro\"}\n}",
        );
        let read = read_settings(
            &path,
            Flavor::Cli,
            EnvValues {
                key: Some(CredentialValue::new("fixture-secret")),
                base_url: None,
            },
        );
        assert_eq!(read.state, SourceState::Ready);
        let candidate = &read.candidates[0];
        assert_eq!(candidate.base_url, DEFAULT_BASE_URL);
        assert_eq!(candidate.credential_state, CredentialState::Present);
        assert_eq!(candidate.models, vec!["gemini-2.5-pro"]);
        assert!(!format!("{candidate:?}").contains("fixture-secret"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_missing_environment_key_is_reported_not_hidden() {
        let home = temp_home("missing");
        let path = write_cli_settings(
            &home,
            r#"{"security":{"auth":{"selectedType":"gemini-api-key"}}}"#,
        );
        let read = read_settings(&path, Flavor::Cli, EnvValues::none());
        let candidate = &read.candidates[0];
        assert_eq!(
            candidate.status_hint,
            Some(CandidateStatus::MissingCredential)
        );
        assert_eq!(candidate.reason_code, Some(codes::CREDENTIAL_MISSING));
        assert!(candidate.credential.is_none());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn oauth_and_vertex_modes_are_explained_without_a_credential() {
        let home = temp_home("modes");
        let oauth = write_cli_settings(
            &home,
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#,
        );
        let read = read_settings(
            &oauth,
            Flavor::Cli,
            EnvValues {
                key: Some(CredentialValue::new("fixture-secret")),
                base_url: None,
            },
        );
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::OauthOnly)
        );
        assert!(read.candidates[0].credential.is_none());

        let vertex = write_cli_settings(&home, r#"{"modelProvider":"vertex-ai"}"#);
        let read = read_settings(&vertex, Flavor::Antigravity, EnvValues::none());
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::Unsupported)
        );
        assert_eq!(
            read.candidates[0].reason_code,
            Some(codes::PROTOCOL_UNSUPPORTED)
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn malformed_settings_fail_with_a_stable_code() {
        let home = temp_home("broken");
        let path = write_cli_settings(&home, "{ not json");
        let read = read_settings(&path, Flavor::Cli, EnvValues::none());
        assert_eq!(read.state, SourceState::Error);
        assert_eq!(read.error_code, Some(codes::SOURCE_PARSE_FAILED));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn the_reader_prefers_the_gemini_cli_settings_file() {
        let home = temp_home("prefer");
        write_cli_settings(
            &home,
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#,
        );
        std::fs::write(
            home.join(".gemini/antigravity-cli/settings.json"),
            r#"{"security":{"auth":{"selectedType":"gemini-api-key"}}}"#,
        )
        .expect("antigravity");
        let read = GeminiCliSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        assert_eq!(
            read.candidates[0].reason_code,
            Some(codes::SUBSCRIPTION_ONLY)
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
