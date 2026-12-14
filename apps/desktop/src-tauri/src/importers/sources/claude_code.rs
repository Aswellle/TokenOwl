//! Claude Code `settings.json` reader (JSONC + BOM tolerated).
//!
//! Only the `env` block is inspected: a custom `ANTHROPIC_BASE_URL` plus an
//! explicit auth token/API key is an importable provider. A settings file
//! without a custom base URL describes Anthropic's own subscription login,
//! which is not an API key and must not be imported.

use super::{AgentConfigSource, clean_label, clean_models, fingerprint_file, read_text};
use crate::credentials::CredentialValue;
use crate::importers::model::{
    CandidateStatus, CredentialState, RawCandidate, SourceRead, WireProtocol, codes,
};
use crate::importers::normalize::normalize_base_url;
use crate::importers::paths::PathResolver;
use serde_json::Value;

pub const SOURCE_ID: &str = "claude-code";
const SOURCE_REF: &str = "settings";

/// Environment keys whose values name a model, not a secret.
const MODEL_KEYS: &[&str] = &[
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_REASONING_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
];

pub struct ClaudeCodeSource;

impl AgentConfigSource for ClaudeCodeSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn read(&self, paths: &PathResolver) -> SourceRead {
        let path = paths.claude_settings();
        let Some(path_ref) = path.as_deref() else {
            return SourceRead::not_found();
        };
        let text = match read_text(Some(path_ref)) {
            Ok(text) => text,
            Err(error) => return error.into_source_read(),
        };
        let value: Value =
            match jsonc_parser::parse_to_serde_value(&text, &jsonc_parser::ParseOptions::default())
            {
                Ok(value) => value,
                Err(_) => return SourceRead::error(codes::SOURCE_PARSE_FAILED),
            };
        parse_settings(&value, fingerprint_file(path.as_deref(), SOURCE_REF))
    }
}

#[allow(clippy::single_match_else)]
fn parse_settings(value: &Value, fingerprint: String) -> SourceRead {
    let env = value.get("env").and_then(Value::as_object);
    let Some(env) = env else {
        // A settings file without `env` is a normal subscription setup.
        let mut read = SourceRead {
            state: crate::importers::model::SourceState::Ready,
            ..SourceRead::default()
        };
        read.notices.push(codes::SUBSCRIPTION_ONLY);
        return read;
    };

    let base_url = env
        .get("ANTHROPIC_BASE_URL")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(base_url) = base_url else {
        let mut read = SourceRead {
            state: crate::importers::model::SourceState::Ready,
            ..SourceRead::default()
        };
        read.notices.push(codes::SUBSCRIPTION_ONLY);
        return read;
    };

    let mut models: Vec<String> = MODEL_KEYS
        .iter()
        .filter_map(|key| env.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    if let Some(model) = value.get("model").and_then(Value::as_str) {
        models.push(model.to_owned());
    }

    let key = env
        .get("ANTHROPIC_AUTH_TOKEN")
        .and_then(Value::as_str)
        .or_else(|| env.get("ANTHROPIC_API_KEY").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let mut candidate = RawCandidate {
        source_id: SOURCE_ID,
        source_ref: SOURCE_REF.to_owned(),
        agent_kind: SOURCE_ID,
        display_name: clean_label("Claude Code").unwrap_or_else(|| "Claude Code".to_owned()),
        base_url: base_url.to_owned(),
        protocol: WireProtocol::Anthropic,
        agent_wire_mode: Some("messages".to_owned()),
        api_key_header: Some("x-api-key".to_owned()),
        credential: key.map(CredentialValue::new),
        credential_state: if key.is_some() {
            CredentialState::Present
        } else {
            CredentialState::Missing
        },
        models: clean_models(models),
        unsupported_fields: Vec::new(),
        warnings: Vec::new(),
        status_hint: None,
        reason_code: None,
        source_fingerprint: fingerprint,
    };

    match normalize_base_url(&candidate.base_url) {
        Ok(endpoint) => {
            if endpoint.loopback {
                candidate.status_hint = Some(CandidateStatus::RequiresReview);
                candidate.reason_code = Some(codes::LOCAL_PROXY_ENDPOINT);
                candidate
                    .warnings
                    .push(codes::LOCAL_PROXY_ENDPOINT.to_owned());
            }
        }
        Err(_) => {
            candidate.status_hint = Some(CandidateStatus::Unsupported);
            candidate.reason_code = Some(codes::ENDPOINT_UNSUPPORTED);
        }
    }
    if candidate.credential.is_none() && candidate.status_hint.is_none() {
        candidate.status_hint = Some(CandidateStatus::MissingCredential);
        candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
    }

    SourceRead::ready(vec![candidate])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importers::model::SourceState;
    use std::path::PathBuf;

    fn resolver(home: &std::path::Path) -> PathResolver {
        PathResolver::new(Some(home.to_path_buf()), None, None, None, None)
    }

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-claude-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".claude")).expect("dir");
        dir
    }

    fn write_settings(home: &std::path::Path, body: &str) {
        std::fs::write(home.join(".claude").join("settings.json"), body).expect("write");
    }

    #[test]
    fn parses_a_jsonc_settings_file_with_a_bom() {
        let home = temp_home("ok");
        write_settings(
            &home,
            "\u{feff}{\n // comment\n \"env\": {\n \"ANTHROPIC_BASE_URL\": \"https://relay.example.com/v1/\",\n \"ANTHROPIC_AUTH_TOKEN\": \"fixture-secret\",\n \"ANTHROPIC_MODEL\": \"claude-sonnet\",\n },\n}",
        );
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        assert_eq!(read.candidates.len(), 1);
        let candidate = &read.candidates[0];
        assert_eq!(candidate.protocol, WireProtocol::Anthropic);
        assert_eq!(candidate.credential_state, CredentialState::Present);
        assert_eq!(candidate.models, vec!["claude-sonnet"]);
        assert_eq!(candidate.status_hint, None);
        let debug = format!("{candidate:?}");
        assert!(!debug.contains("fixture-secret"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn subscription_only_settings_produce_a_notice_not_a_candidate() {
        let home = temp_home("sub");
        write_settings(
            &home,
            r#"{"env":{"CLAUDE_CODE_MAX_OUTPUT_TOKENS":"32000"}}"#,
        );
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert!(read.candidates.is_empty());
        assert!(read.notices.contains(&codes::SUBSCRIPTION_ONLY));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn missing_credentials_and_malformed_endpoints_are_explained() {
        let home = temp_home("bad");
        write_settings(
            &home,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://relay.example.com"}}"#,
        );
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::MissingCredential)
        );

        write_settings(
            &home,
            r#"{"env":{"ANTHROPIC_BASE_URL":"not a url","ANTHROPIC_API_KEY":"k"}}"#,
        );
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::Unsupported)
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn loopback_proxies_are_reviewed_not_imported_blindly() {
        let home = temp_home("loop");
        write_settings(
            &home,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:4000","ANTHROPIC_AUTH_TOKEN":"k"}}"#,
        );
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert_eq!(
            read.candidates[0].status_hint,
            Some(CandidateStatus::RequiresReview)
        );
        assert_eq!(
            read.candidates[0].reason_code,
            Some(codes::LOCAL_PROXY_ENDPOINT)
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn malformed_json_fails_the_source_with_a_stable_code() {
        let home = temp_home("parse");
        write_settings(&home, "{ nope");
        let read = ClaudeCodeSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Error);
        assert_eq!(read.error_code, Some(codes::SOURCE_PARSE_FAILED));
        let _ = std::fs::remove_dir_all(home);
    }
}
