//! Codex CLI `config.toml` reader.
//!
//! `model_providers.*` entries are normalized one by one. A custom
//! `http_headers` table is flagged for review instead of imported: `TokenOwl`'s
//! credential abstraction cannot represent arbitrary secret headers, and the
//! values must never reach a DTO or the database.

use super::{
    AgentConfigSource, clean_label, clean_models, fingerprint_file, fingerprint_parts, read_text,
};
use crate::credentials::CredentialValue;
use crate::importers::model::{
    CandidateStatus, CredentialState, RawCandidate, SourceRead, WireProtocol, codes,
};
use crate::importers::normalize::normalize_base_url;
use crate::importers::paths::PathResolver;
use toml::Value;

pub const SOURCE_ID: &str = "codex";
const SOURCE_REF: &str = "config";

pub struct CodexSource;

impl AgentConfigSource for CodexSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "Codex CLI"
    }

    fn read(&self, paths: &PathResolver) -> SourceRead {
        let path = paths.codex_config();
        let Some(path_ref) = path.as_deref() else {
            return SourceRead::not_found();
        };
        let text = match read_text(Some(path_ref)) {
            Ok(text) => text,
            Err(error) => return error.into_source_read(),
        };
        let value: Value = match toml::from_str(&text) {
            Ok(value) => value,
            Err(_) => return SourceRead::error(codes::SOURCE_PARSE_FAILED),
        };
        parse_config(&value, fingerprint_file(path.as_deref(), SOURCE_REF))
    }
}

#[allow(clippy::too_many_lines)]
fn parse_config(value: &Value, fingerprint: String) -> SourceRead {
    let Some(root) = value.as_table() else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };
    let Some(providers) = root.get("model_providers").and_then(Value::as_table) else {
        let mut read = SourceRead {
            state: crate::importers::model::SourceState::Ready,
            ..SourceRead::default()
        };
        read.notices.push(codes::SUBSCRIPTION_ONLY);
        return read;
    };
    if providers.is_empty() {
        let mut read = SourceRead {
            state: crate::importers::model::SourceState::Ready,
            ..SourceRead::default()
        };
        read.notices.push(codes::SUBSCRIPTION_ONLY);
        return read;
    }

    let root_model = root.get("model").and_then(Value::as_str);
    let profiles = root.get("profiles").and_then(Value::as_table);
    let mut candidates = Vec::new();
    for (provider_id, entry) in providers {
        if candidates.len() >= crate::importers::model::MAX_CANDIDATES_PER_SOURCE {
            break;
        }
        let Some(table) = entry.as_table() else {
            continue;
        };
        let base_url = table
            .get("base_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if base_url.is_empty() {
            continue;
        }
        let wire_api = table
            .get("wire_api")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let display = table
            .get("name")
            .and_then(Value::as_str)
            .and_then(clean_label)
            .or_else(|| clean_label(provider_id))
            .unwrap_or_else(|| "Codex CLI".to_owned());

        let key = table
            .get("experimental_bearer_token")
            .and_then(Value::as_str)
            .or_else(|| table.get("api_key").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                table
                    .get("env_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .and_then(|name| std::env::var(name).ok())
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            });

        let has_headers = table
            .get("http_headers")
            .and_then(Value::as_table)
            .is_some_and(|headers| !headers.is_empty());

        let mut models = Vec::new();
        if let Some(model) = root_model {
            models.push(model.to_owned());
        }
        if let Some(profiles) = profiles {
            for profile in profiles.values() {
                let Some(profile) = profile.as_table() else {
                    continue;
                };
                if profile.get("model_provider").and_then(Value::as_str) == Some(provider_id)
                    && let Some(model) = profile.get("model").and_then(Value::as_str)
                {
                    models.push(model.to_owned());
                }
            }
        }

        let key_present = key.is_some();
        let source_fingerprint = fingerprint_parts(&[
            &fingerprint,
            provider_id,
            base_url,
            wire_api.as_deref().unwrap_or(""),
        ]);
        let mut candidate = RawCandidate {
            source_id: SOURCE_ID,
            source_ref: provider_id.clone(),
            agent_kind: SOURCE_ID,
            display_name: display,
            base_url: base_url.to_owned(),
            protocol: WireProtocol::OpenAiCompatible,
            agent_wire_mode: wire_api,
            api_key_header: Some("Authorization".to_owned()),
            credential: key.map(CredentialValue::new),
            credential_state: if key_present {
                CredentialState::Present
            } else {
                CredentialState::Missing
            },
            models: clean_models(models),
            unsupported_fields: if has_headers {
                vec!["http_headers".to_owned()]
            } else {
                Vec::new()
            },
            warnings: Vec::new(),
            status_hint: None,
            reason_code: None,
            source_fingerprint,
        };

        if normalize_base_url(&candidate.base_url).is_err() {
            candidate.status_hint = Some(CandidateStatus::Unsupported);
            candidate.reason_code = Some(codes::ENDPOINT_UNSUPPORTED);
        } else if has_headers {
            candidate.status_hint = Some(CandidateStatus::RequiresReview);
            candidate.reason_code = Some(codes::CUSTOM_HEADERS_UNSUPPORTED);
            candidate
                .warnings
                .push(codes::CUSTOM_HEADERS_UNSUPPORTED.to_owned());
        } else if candidate.credential.is_none() {
            candidate.status_hint = Some(CandidateStatus::MissingCredential);
            candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
        }
        candidates.push(candidate);
    }

    if candidates.is_empty() {
        let mut read = SourceRead {
            state: crate::importers::model::SourceState::Ready,
            ..SourceRead::default()
        };
        read.notices.push(codes::SUBSCRIPTION_ONLY);
        return read;
    }
    SourceRead::ready(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importers::model::SourceState;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-codex-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".codex")).expect("dir");
        dir
    }

    fn resolver(home: &std::path::Path) -> PathResolver {
        PathResolver::new(Some(home.to_path_buf()), None, None, None, None)
    }

    fn write_config(home: &std::path::Path, body: &str) {
        std::fs::write(home.join(".codex").join("config.toml"), body).expect("write");
    }

    #[test]
    fn parses_providers_profiles_and_tokens() {
        let home = temp_home("ok");
        write_config(
            &home,
            r#"
model = "gpt-5"
model_provider = "relay"

[model_providers.relay]
name = "Relay"
base_url = "https://relay.example.com/v1"
wire_api = "chat"
experimental_bearer_token = "TOKENOWL_TEST_TOKEN"

[model_providers.other]
name = "Other"
base_url = "https://other.example.com/v1"
wire_api = "responses"
env_key = "TOKENOWL_CODEX_TEST_MISSING"

[profiles.fast]
model_provider = "relay"
model = "gpt-5-mini"
"#,
        );
        let read = CodexSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        assert_eq!(read.candidates.len(), 2);
        let relay = read
            .candidates
            .iter()
            .find(|candidate| candidate.source_ref == "relay")
            .expect("relay");
        assert_eq!(relay.credential_state, CredentialState::Present);
        assert_eq!(relay.agent_wire_mode.as_deref(), Some("chat"));
        assert_eq!(relay.models, vec!["gpt-5", "gpt-5-mini"]);
        let other = read
            .candidates
            .iter()
            .find(|candidate| candidate.source_ref == "other")
            .expect("other");
        assert_eq!(other.status_hint, Some(CandidateStatus::MissingCredential));
        assert!(!format!("{relay:?}").contains("TOKENOWL_TEST_TOKEN"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn custom_headers_are_reviewed_and_never_exposed() {
        let home = temp_home("headers");
        write_config(
            &home,
            r#"
[model_providers.relay]
base_url = "https://relay.example.com/v1"
experimental_bearer_token = "TOKENOWL_TEST_TOKEN"
http_headers = { "X-Custom" = "fixture-header-value" }
"#,
        );
        let read = CodexSource.read(&resolver(&home));
        let candidate = &read.candidates[0];
        assert_eq!(candidate.status_hint, Some(CandidateStatus::RequiresReview));
        assert_eq!(
            candidate.reason_code,
            Some(codes::CUSTOM_HEADERS_UNSUPPORTED)
        );
        let debug = format!("{candidate:?}");
        assert!(!debug.contains("fixture-header-value"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_config_without_providers_is_a_subscription_notice() {
        let home = temp_home("sub");
        write_config(&home, "model = \"gpt-5\"\n");
        let read = CodexSource.read(&resolver(&home));
        assert!(read.candidates.is_empty());
        assert!(read.notices.contains(&codes::SUBSCRIPTION_ONLY));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn malformed_toml_reports_a_parse_failure() {
        let home = temp_home("parse");
        write_config(&home, "[model_providers.relay\n");
        let read = CodexSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Error);
        assert_eq!(read.error_code, Some(codes::SOURCE_PARSE_FAILED));
        let _ = std::fs::remove_dir_all(home);
    }
}
