//! CC Switch reader: the SQLite database is preferred, with the legacy JSON
//! file as a fallback. Both are opened read-only and never migrated.
//!
//! Real row shapes (verified against a current installation):
//! - `app_type=claude` / `claude-desktop`: `settings_config.env` carries
//!   `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`.
//! - `app_type=codex`: `settings_config.auth.OPENAI_API_KEY` plus a TOML
//!   `settings_config.config` string with `model_providers.*`.
//! - `app_type=hermes`: flat `base_url` / `api_key` / `api_mode` / `models`.
//! - `app_type=pi`: flat `baseUrl` / `apiKey` / `api` / `models`.
//!
//! Other app types are skipped with a stable notice; their schemas are not
//! guessed.

use super::{
    AgentConfigSource, MAX_ROW_BYTES, clean_label, clean_models, fingerprint_file,
    fingerprint_parts, open_sqlite_read_only, read_text,
};
use crate::credentials::CredentialValue;
use crate::importers::model::{
    CandidateStatus, CredentialState, MAX_CANDIDATES_PER_SOURCE, RawCandidate, SourceRead,
    SourceState, WireProtocol, codes,
};
use crate::importers::normalize::normalize_base_url;
use crate::importers::paths::PathResolver;
use serde_json::Value;
use std::path::Path;

pub const SOURCE_ID: &str = "cc-switch";
const MAX_ROWS: usize = 500;

pub struct CcSwitchSource;

impl AgentConfigSource for CcSwitchSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "CC Switch"
    }

    fn read(&self, paths: &PathResolver) -> SourceRead {
        if let Some(db) = paths.cc_switch_db().filter(|path| path.is_file()) {
            return read_database(&db);
        }
        if let Some(json) = paths.cc_switch_json().filter(|path| path.is_file()) {
            return read_legacy_json(&json);
        }
        SourceRead::not_found()
    }
}

#[allow(clippy::too_many_lines)]
fn read_database(path: &Path) -> SourceRead {
    let connection = match open_sqlite_read_only(path) {
        Ok(connection) => connection,
        Err(code) => return SourceRead::error(code),
    };
    let fingerprint = fingerprint_file(Some(path), "cc-switch:db");
    let rows = connection.prepare(
        "SELECT id, app_type, name, settings_config FROM providers ORDER BY sort_index, id LIMIT ?1",
    );
    let Ok(mut statement) = rows else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };
    let mapped = statement.query_map([i64::try_from(MAX_ROWS).unwrap_or(i64::MAX)], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    });
    let Ok(mut rows) = mapped else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };

    let mut read = SourceRead {
        state: SourceState::Ready,
        ..SourceRead::default()
    };
    let mut parsed_rows = 0usize;
    let mut skipped_rows = 0usize;
    while let Some(Ok((id, app_type, name, settings))) = rows.next() {
        parsed_rows += 1;
        if settings.len() > MAX_ROW_BYTES {
            skipped_rows += 1;
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&settings) else {
            skipped_rows += 1;
            continue;
        };
        let before = read.candidates.len();
        let row_fingerprint = fingerprint_parts(&[&fingerprint, &id, &app_type, &name]);
        match app_type.as_str() {
            "claude" | "claude-desktop" => {
                if let Some(candidate) =
                    claude_env_candidate(&value, &id, &app_type, &name, row_fingerprint)
                {
                    read.candidates.push(candidate);
                }
            }
            "codex" => {
                read.candidates
                    .extend(codex_candidates(&value, &id, &name, row_fingerprint));
            }
            "hermes" => {
                if let Some(candidate) = flat_candidate(
                    &value,
                    &id,
                    "hermes",
                    &name,
                    row_fingerprint,
                    value.get("base_url").and_then(Value::as_str),
                    value.get("api_key").and_then(Value::as_str),
                    value
                        .get("api_mode")
                        .and_then(Value::as_str)
                        .map_or(WireProtocol::OpenAiCompatible, protocol_from_mode),
                    model_ids_from_array(value.get("models")),
                ) {
                    read.candidates.push(candidate);
                }
            }
            "pi" => {
                if let Some(candidate) = flat_candidate(
                    &value,
                    &id,
                    "pi",
                    &name,
                    row_fingerprint,
                    value.get("baseUrl").and_then(Value::as_str),
                    value.get("apiKey").and_then(Value::as_str),
                    value
                        .get("api")
                        .and_then(Value::as_str)
                        .map_or(WireProtocol::OpenAiCompatible, protocol_from_mode),
                    model_ids_from_array(value.get("models")),
                ) {
                    read.candidates.push(candidate);
                }
            }
            "gemini" => {
                if let Some(candidate) = gemini_candidate(&value, &id, &name, row_fingerprint) {
                    read.candidates.push(candidate);
                }
            }
            _ => {
                skipped_rows += 1;
            }
        }
        if read.candidates.len() == before {
            skipped_rows += 1;
        }
        if read.candidates.len() >= MAX_CANDIDATES_PER_SOURCE {
            break;
        }
    }
    if parsed_rows == 0 && skipped_rows > 0 {
        return SourceRead::error(codes::SOURCE_PARSE_FAILED);
    }
    if skipped_rows > 0 {
        read.state = SourceState::Partial;
        read.notices.push(codes::SOURCE_SCHEMA_UNSUPPORTED);
    }
    read
}

fn claude_env_candidate(
    value: &Value,
    id: &str,
    app_type: &str,
    name: &str,
    fingerprint: String,
) -> Option<RawCandidate> {
    let env = value.get("env")?.as_object()?;
    let base_url = env
        .get("ANTHROPIC_BASE_URL")
        .and_then(Value::as_str)?
        .trim();
    if base_url.is_empty() {
        return None;
    }
    let key = env
        .get("ANTHROPIC_AUTH_TOKEN")
        .and_then(Value::as_str)
        .or_else(|| env.get("ANTHROPIC_API_KEY").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let models = env
        .iter()
        .filter(|(key, _)| key.contains("MODEL"))
        .filter_map(|(_, value)| value.as_str().map(str::to_owned));
    Some(finalize(RawCandidate {
        source_id: SOURCE_ID,
        source_ref: format!("{app_type}:{id}"),
        agent_kind: "cc-switch",
        display_name: clean_label(name).unwrap_or_else(|| "CC Switch".to_owned()),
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
    }))
}

fn codex_candidates(value: &Value, id: &str, name: &str, fingerprint: String) -> Vec<RawCandidate> {
    let key = value
        .get("auth")
        .and_then(|auth| auth.get("OPENAI_API_KEY"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(config) = value.get("config").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Ok(config) = toml::from_str::<toml::Value>(config) else {
        return Vec::new();
    };
    let Some(providers) = config
        .get("model_providers")
        .and_then(toml::Value::as_table)
    else {
        return Vec::new();
    };
    let root_model = config.get("model").and_then(toml::Value::as_str);
    let mut candidates = Vec::new();
    for (provider_id, entry) in providers {
        let Some(table) = entry.as_table() else {
            continue;
        };
        let Some(base_url) = table.get("base_url").and_then(toml::Value::as_str) else {
            continue;
        };
        let wire_api = table
            .get("wire_api")
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        let display = table
            .get("name")
            .and_then(toml::Value::as_str)
            .and_then(clean_label)
            .or_else(|| clean_label(name))
            .unwrap_or_else(|| "CC Switch".to_owned());
        let mut models: Vec<String> = root_model.map(str::to_owned).into_iter().collect();
        for profile in config
            .get("profiles")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|profiles| profiles.values())
        {
            if profile.get("model_provider").and_then(toml::Value::as_str) == Some(provider_id)
                && let Some(model) = profile.get("model").and_then(toml::Value::as_str)
            {
                models.push(model.to_owned());
            }
        }
        let key_present = key.is_some();
        let source_fingerprint = fingerprint_parts(&[
            &fingerprint,
            provider_id,
            base_url,
            wire_api.as_deref().unwrap_or(""),
        ]);
        candidates.push(finalize(RawCandidate {
            source_id: SOURCE_ID,
            source_ref: format!("codex:{id}:{provider_id}"),
            agent_kind: "cc-switch",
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
            unsupported_fields: Vec::new(),
            warnings: Vec::new(),
            status_hint: None,
            reason_code: None,
            source_fingerprint,
        }));
    }
    candidates
}

#[allow(clippy::too_many_arguments)]
fn flat_candidate(
    _value: &Value,
    id: &str,
    app_type: &str,
    name: &str,
    fingerprint: String,
    base_url: Option<&str>,
    key: Option<&str>,
    protocol: WireProtocol,
    models: Vec<String>,
) -> Option<RawCandidate> {
    let base_url = base_url?.trim();
    if base_url.is_empty() {
        return None;
    }
    let key = key.map(str::trim).filter(|value| !value.is_empty());
    Some(finalize(RawCandidate {
        source_id: SOURCE_ID,
        source_ref: format!("{app_type}:{id}"),
        agent_kind: "cc-switch",
        display_name: clean_label(name).unwrap_or_else(|| "CC Switch".to_owned()),
        base_url: base_url.to_owned(),
        protocol,
        agent_wire_mode: None,
        api_key_header: Some(protocol_header(protocol).to_owned()),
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
    }))
}

fn gemini_candidate(
    value: &Value,
    id: &str,
    name: &str,
    fingerprint: String,
) -> Option<RawCandidate> {
    let config = value.get("config")?;
    let env = config.get("env").unwrap_or(config);
    let base_url = env
        .get("GOOGLE_GEMINI_BASE_URL")
        .and_then(Value::as_str)
        .or_else(|| env.get("GEMINI_BASE_URL").and_then(Value::as_str))
        .unwrap_or("https://generativelanguage.googleapis.com/v1beta");
    let key = env
        .get("GEMINI_API_KEY")
        .and_then(Value::as_str)
        .or_else(|| env.get("GOOGLE_API_KEY").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    Some(finalize(RawCandidate {
        source_id: SOURCE_ID,
        source_ref: format!("gemini:{id}"),
        agent_kind: "cc-switch",
        display_name: clean_label(name).unwrap_or_else(|| "Gemini CLI".to_owned()),
        base_url: base_url.to_owned(),
        protocol: WireProtocol::GoogleAi,
        agent_wire_mode: Some("gemini".to_owned()),
        api_key_header: Some("x-goog-api-key".to_owned()),
        credential: key.map(CredentialValue::new),
        credential_state: if key.is_some() {
            CredentialState::Present
        } else {
            CredentialState::Missing
        },
        models: Vec::new(),
        unsupported_fields: Vec::new(),
        warnings: Vec::new(),
        status_hint: None,
        reason_code: None,
        source_fingerprint: fingerprint,
    }))
}

#[allow(clippy::single_match_else)]
fn finalize(mut candidate: RawCandidate) -> RawCandidate {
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
    if candidate.credential.is_none() && candidate.status_hint.is_none() {
        candidate.status_hint = Some(CandidateStatus::MissingCredential);
        candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
    }
    candidate
}

fn protocol_from_mode(mode: &str) -> WireProtocol {
    let mode = mode.to_ascii_lowercase();
    if mode.contains("anthropic") {
        WireProtocol::Anthropic
    } else if mode.contains("gemini") || mode.contains("google") {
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

fn model_ids_from_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            model
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| model.as_str())
        })
        .map(str::to_owned)
        .collect()
}

fn read_legacy_json(path: &Path) -> SourceRead {
    let text = match read_text(Some(path)) {
        Ok(text) => text,
        Err(error) => return error.into_source_read(),
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return SourceRead::error(codes::SOURCE_PARSE_FAILED);
    };
    let Some(rows) = value.get("providers").and_then(Value::as_array) else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };
    let fingerprint = fingerprint_file(Some(path), "cc-switch:json");
    let mut read = SourceRead {
        state: SourceState::Ready,
        ..SourceRead::default()
    };
    for (index, row) in rows.iter().take(MAX_ROWS).enumerate() {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .map_or_else(|| format!("row-{index}"), str::to_owned);
        let app_type = row
            .get("app_type")
            .and_then(Value::as_str)
            .unwrap_or("claude");
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("CC Switch");
        let settings = row
            .get("settings_config")
            .or_else(|| row.get("settingsConfig"))
            .cloned()
            .unwrap_or(Value::Null);
        let row_fingerprint = fingerprint_parts(&[&fingerprint, &id, app_type]);
        match app_type {
            "claude" | "claude-desktop" => {
                if let Some(candidate) =
                    claude_env_candidate(&settings, &id, app_type, name, row_fingerprint)
                {
                    read.candidates.push(candidate);
                }
            }
            "codex" => {
                read.candidates
                    .extend(codex_candidates(&settings, &id, name, row_fingerprint));
            }
            _ => {}
        }
    }
    read
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importers::model::SourceState;
    use rusqlite::Connection;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-ccswitch-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".cc-switch")).expect("dir");
        dir
    }

    fn resolver(home: &std::path::Path) -> PathResolver {
        PathResolver::new(Some(home.to_path_buf()), None, None, None, None)
    }

    fn seed_db(path: &Path) {
        let connection = Connection::open(path).expect("create db");
        connection
            .execute_batch(
                "CREATE TABLE providers (
                    id TEXT NOT NULL, app_type TEXT NOT NULL, name TEXT NOT NULL,
                    settings_config TEXT NOT NULL, sort_index INTEGER,
                    PRIMARY KEY (id, app_type)
                );
                INSERT INTO providers VALUES
                  ('a','claude','Relay', '{\"env\":{\"ANTHROPIC_BASE_URL\":\"https://relay.example.com/v1\",\"ANTHROPIC_AUTH_TOKEN\":\"fixture-secret\",\"ANTHROPIC_MODEL\":\"claude-sonnet\"}}',0),
                  ('b','codex','Codex Relay', '{\"auth\":{\"OPENAI_API_KEY\":\"fixture-secret\"},\"config\":\"model = \\\"gpt-5\\\"\\n[model_providers.relay]\\nbase_url = \\\"https://codex.example.com/v1\\\"\\nwire_api = \\\"chat\\\"\"}',1),
                  ('c','hermes','Hermes', '{\"base_url\":\"https://hermes.example.com/v1\",\"api_key\":\"fixture-secret\",\"api_mode\":\"openai\",\"models\":[{\"id\":\"hermes-1\"}]}',2);",
            )
            .expect("seed");
    }

    #[test]
    fn reads_known_app_types_from_a_read_only_database() {
        let home = temp_home("db");
        let db = home.join(".cc-switch").join("cc-switch.db");
        seed_db(&db);
        let before = std::fs::read(&db).expect("read before");
        let read = CcSwitchSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        assert_eq!(read.candidates.len(), 3);
        assert!(
            read.candidates
                .iter()
                .all(|candidate| candidate.credential.is_some())
        );
        let codex = read
            .candidates
            .iter()
            .find(|candidate| candidate.source_ref.starts_with("codex:"))
            .expect("codex");
        assert_eq!(codex.models, vec!["gpt-5"]);
        assert_eq!(codex.agent_wire_mode.as_deref(), Some("chat"));
        let after = std::fs::read(&db).expect("read after");
        assert_eq!(before, after, "the source database must not be modified");
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn unsupported_app_types_are_reported_as_partial_not_silently_dropped() {
        let home = temp_home("partial");
        let db = home.join(".cc-switch").join("cc-switch.db");
        let connection = Connection::open(&db).expect("create");
        connection
            .execute_batch(
                "CREATE TABLE providers (id TEXT, app_type TEXT, name TEXT, settings_config TEXT, sort_index INTEGER);
                 INSERT INTO providers VALUES ('x','grokbuild','Grok','{\"config\":\"\"}',0);",
            )
            .expect("seed");
        drop(connection);
        let read = CcSwitchSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Partial);
        assert!(read.notices.contains(&codes::SOURCE_SCHEMA_UNSUPPORTED));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn missing_database_and_json_are_not_found() {
        let home = temp_home("none");
        let read = CcSwitchSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::NotFound);
        let _ = std::fs::remove_dir_all(home);
    }
}
