//! `OpenCode` reader: `auth.json` supplies credentials; the user's `OpenCode`
//! config supplies an endpoint for custom providers.
//!
//! Only `type=api` entries are importable. `oauth`/`wellknown` entries are
//! subscription/login state and are surfaced as OAuth-only candidates so the
//! UI can explain why they are skipped. A provider id with neither a known
//! endpoint nor a configured `baseURL` cannot be constructed safely and is
//! reported as unsupported rather than guessed.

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

pub const SOURCE_ID: &str = "opencode";

pub struct OpenCodeSource;

impl AgentConfigSource for OpenCodeSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    #[allow(clippy::too_many_lines)]
    fn read(&self, paths: &PathResolver) -> SourceRead {
        let auth_path = paths.opencode_auth();
        let Some(auth_path_ref) = auth_path.as_deref() else {
            return SourceRead::not_found();
        };
        if !auth_path_ref.is_file() {
            return SourceRead::not_found();
        }
        let auth_text = match read_text(Some(auth_path_ref)) {
            Ok(text) => text,
            Err(error) => return error.into_source_read(),
        };
        let Ok(auth) = serde_json::from_str::<Value>(&auth_text) else {
            return SourceRead::error(codes::SOURCE_PARSE_FAILED);
        };
        let Some(entries) = auth.as_object() else {
            return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
        };

        let config = read_config(&paths.opencode_configs());
        let auth_fingerprint = fingerprint_file(Some(auth_path_ref), "opencode:auth");
        let config_fingerprint = paths
            .opencode_configs()
            .iter()
            .find(|path| path.is_file())
            .map(|path| fingerprint_file(Some(path), "opencode:config"))
            .unwrap_or_default();

        let mut read = SourceRead {
            state: SourceState::Ready,
            ..SourceRead::default()
        };
        let mut unsupported = 0usize;
        for (provider_id, entry) in entries {
            if read.candidates.len() >= crate::importers::model::MAX_CANDIDATES_PER_SOURCE {
                break;
            }
            let Some(entry) = entry.as_object() else {
                unsupported += 1;
                continue;
            };
            let auth_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let key = entry
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let configured = config
                .as_ref()
                .and_then(|config| config.get("provider"))
                .and_then(|providers| providers.get(provider_id));
            let base_url = configured
                .and_then(|provider| provider.get("options"))
                .and_then(|options| options.get("baseURL"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .or_else(|| preset(provider_id).map(|(url, _)| url.to_owned()));
            let protocol = configured
                .and_then(|provider| provider.get("npm"))
                .and_then(Value::as_str)
                .map(protocol_from_npm)
                .or_else(|| preset(provider_id).map(|(_, protocol)| protocol))
                .unwrap_or(WireProtocol::OpenAiCompatible);
            let models: Vec<String> = configured
                .and_then(|provider| provider.get("models"))
                .and_then(Value::as_object)
                .map(|models| models.keys().cloned().collect())
                .unwrap_or_default();
            let fingerprint = fingerprint_parts(&[
                &auth_fingerprint,
                &config_fingerprint,
                provider_id,
                auth_type,
            ]);

            let mut candidate = RawCandidate {
                source_id: SOURCE_ID,
                source_ref: format!("opencode:{provider_id}"),
                agent_kind: "opencode",
                display_name: clean_label(provider_id).unwrap_or_else(|| "OpenCode".to_owned()),
                base_url: base_url.clone().unwrap_or_default(),
                protocol,
                agent_wire_mode: None,
                api_key_header: Some(protocol_header(protocol).to_owned()),
                credential: None,
                credential_state: CredentialState::Unknown,
                models: clean_models(models),
                unsupported_fields: Vec::new(),
                warnings: Vec::new(),
                status_hint: None,
                reason_code: None,
                source_fingerprint: fingerprint,
            };

            match auth_type {
                "api" => {
                    candidate.credential = key.map(CredentialValue::new);
                    candidate.credential_state = if key.is_some() {
                        CredentialState::Present
                    } else {
                        CredentialState::Missing
                    };
                    if base_url.is_none() {
                        candidate.status_hint = Some(CandidateStatus::Unsupported);
                        candidate.reason_code = Some(codes::ENDPOINT_UNSUPPORTED);
                    } else if key.is_none() {
                        candidate.status_hint = Some(CandidateStatus::MissingCredential);
                        candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
                    }
                }
                "oauth" | "wellknown" => {
                    candidate.status_hint = Some(CandidateStatus::OauthOnly);
                    candidate.reason_code = Some(codes::SUBSCRIPTION_ONLY);
                    candidate.credential_state = CredentialState::NotApplicable;
                }
                _ => {
                    candidate.status_hint = Some(CandidateStatus::Unsupported);
                    candidate.reason_code = Some(codes::SOURCE_SCHEMA_UNSUPPORTED);
                    candidate.credential_state = CredentialState::NotApplicable;
                }
            }

            if let Some(url) = base_url
                && normalize_base_url(&url).is_err()
            {
                candidate.status_hint = Some(CandidateStatus::Unsupported);
                candidate.reason_code = Some(codes::ENDPOINT_UNSUPPORTED);
            }
            read.candidates.push(candidate);
        }

        if read.candidates.is_empty() && unsupported > 0 {
            read.state = SourceState::Partial;
            read.error_code = Some(codes::SOURCE_SCHEMA_UNSUPPORTED);
        }
        read
    }
}

fn read_config(paths: &[std::path::PathBuf]) -> Option<Value> {
    for path in paths {
        let Some(path) = path.is_file().then_some(path) else {
            continue;
        };
        let Ok(text) = read_text(Some(path)) else {
            continue;
        };
        if let Ok(value) =
            jsonc_parser::parse_to_serde_value(&text, &jsonc_parser::ParseOptions::default())
        {
            return Some(value);
        }
    }
    None
}

/// A deliberately small, controlled map of well-known `OpenCode` provider ids
/// to their public endpoints. Unknown ids need a configured `baseURL`.
fn preset(id: &str) -> Option<(&'static str, WireProtocol)> {
    Some(match id {
        "anthropic" => ("https://api.anthropic.com", WireProtocol::Anthropic),
        "openai" => ("https://api.openai.com/v1", WireProtocol::OpenAiCompatible),
        "google" | "google-vertex" => (
            "https://generativelanguage.googleapis.com/v1beta",
            WireProtocol::GoogleAi,
        ),
        "openrouter" => (
            "https://openrouter.ai/api/v1",
            WireProtocol::OpenAiCompatible,
        ),
        "deepseek" => ("https://api.deepseek.com", WireProtocol::OpenAiCompatible),
        "groq" => (
            "https://api.groq.com/openai/v1",
            WireProtocol::OpenAiCompatible,
        ),
        "xai" => ("https://api.x.ai/v1", WireProtocol::OpenAiCompatible),
        "mistral" => ("https://api.mistral.ai/v1", WireProtocol::OpenAiCompatible),
        "together" => (
            "https://api.together.xyz/v1",
            WireProtocol::OpenAiCompatible,
        ),
        "fireworks" => (
            "https://api.fireworks.ai/inference/v1",
            WireProtocol::OpenAiCompatible,
        ),
        "cerebras" => ("https://api.cerebras.ai/v1", WireProtocol::OpenAiCompatible),
        "moonshotai" | "kimi" => ("https://api.moonshot.cn/v1", WireProtocol::OpenAiCompatible),
        "zhipuai" | "zai" => (
            "https://open.bigmodel.cn/api/paas/v4",
            WireProtocol::OpenAiCompatible,
        ),
        "siliconflow" => (
            "https://api.siliconflow.cn/v1",
            WireProtocol::OpenAiCompatible,
        ),
        _ => return None,
    })
}

fn protocol_from_npm(npm: &str) -> WireProtocol {
    let npm = npm.to_ascii_lowercase();
    if npm.contains("anthropic") {
        WireProtocol::Anthropic
    } else if npm.contains("google") || npm.contains("gemini") {
        WireProtocol::GoogleAi
    } else {
        WireProtocol::OpenAiCompatible
    }
}

fn protocol_header(protocol: WireProtocol) -> &'static str {
    match protocol {
        WireProtocol::Anthropic => "x-api-key",
        WireProtocol::GoogleAi => "x-goog-api-key",
        WireProtocol::OpenAiCompatible | WireProtocol::Unknown => "Authorization",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-opencode-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".config").join("opencode")).expect("dir");
        std::fs::create_dir_all(dir.join(".local").join("share").join("opencode")).expect("dir");
        dir
    }

    fn resolver(home: &std::path::Path) -> PathResolver {
        PathResolver::new(
            Some(home.to_path_buf()),
            Some(home.join(".config")),
            Some(home.join(".local").join("share")),
            None,
            None,
        )
    }

    #[test]
    fn api_keys_use_presets_and_oauth_entries_are_explained() {
        let home = temp_home("ok");
        std::fs::write(
            home.join(".local/share/opencode/auth.json"),
            r#"{
              "deepseek": {"type": "api", "key": "TOKENOWL_TEST_TOKEN"},
              "github-copilot": {"type": "oauth", "access": "fixture-token"}
            }"#,
        )
        .expect("auth");
        let read = OpenCodeSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        let deepseek = read
            .candidates
            .iter()
            .find(|candidate| candidate.source_ref == "opencode:deepseek")
            .expect("deepseek");
        assert_eq!(deepseek.base_url, "https://api.deepseek.com");
        assert_eq!(deepseek.credential_state, CredentialState::Present);
        let oauth = read
            .candidates
            .iter()
            .find(|candidate| candidate.source_ref == "opencode:github-copilot")
            .expect("oauth");
        assert_eq!(oauth.status_hint, Some(CandidateStatus::OauthOnly));
        assert!(oauth.credential.is_none());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn custom_endpoints_come_from_the_user_config_not_from_guessing() {
        let home = temp_home("custom");
        std::fs::write(
            home.join(".config/opencode/opencode.json"),
            r#"{"provider":{"myrelay":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"https://relay.example.com/v1"},"models":{"relay-1":{}}}}}"#,
        )
        .expect("config");
        std::fs::write(
            home.join(".local/share/opencode/auth.json"),
            r#"{"myrelay":{"type":"api","key":"TOKENOWL_TEST_TOKEN"}}"#,
        )
        .expect("auth");
        let read = OpenCodeSource.read(&resolver(&home));
        let candidate = &read.candidates[0];
        assert_eq!(candidate.base_url, "https://relay.example.com/v1");
        assert_eq!(candidate.models, vec!["relay-1"]);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn an_unknown_provider_without_an_endpoint_is_unsupported() {
        let home = temp_home("unknown");
        std::fs::write(
            home.join(".local/share/opencode/auth.json"),
            r#"{"mystery":{"type":"api","key":"TOKENOWL_TEST_TOKEN"}}"#,
        )
        .expect("auth");
        let read = OpenCodeSource.read(&resolver(&home));
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::Unsupported)
        );
        assert_eq!(
            read.candidates[0].reason_code,
            Some(codes::ENDPOINT_UNSUPPORTED)
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
