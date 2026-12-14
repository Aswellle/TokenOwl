//! Alma reader.
//!
//! Alma keeps providers inside its own SQLite database. The database is
//! opened read-only and the provider table is detected through
//! `PRAGMA table_info`; only columns from a fixed allow-list are selected and
//! every identifier is quoted. An unrecognized schema is reported as
//! unsupported instead of guessing column meanings.

use super::{
    AgentConfigSource, MAX_ROW_BYTES, clean_label, clean_models, fingerprint_file,
    fingerprint_parts, open_sqlite_read_only,
};
use crate::credentials::CredentialValue;
use crate::importers::model::{
    CandidateStatus, CredentialState, MAX_CANDIDATES_PER_SOURCE, RawCandidate, SourceRead,
    SourceState, WireProtocol, codes,
};
use crate::importers::normalize::normalize_base_url;
use crate::importers::paths::PathResolver;
use rusqlite::Connection;
use serde_json::Value;
use std::path::Path;

pub const SOURCE_ID: &str = "alma";
const MAX_ROWS: usize = 500;
const TABLE_CANDIDATES: [&str; 3] = ["providers", "provider_profiles", "model_providers"];

pub struct AlmaSource;

impl AgentConfigSource for AlmaSource {
    fn id(&self) -> &'static str {
        SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        "Alma"
    }

    fn read(&self, paths: &PathResolver) -> SourceRead {
        let Some(db) = paths.alma_db().filter(|path| path.is_file()) else {
            return SourceRead::not_found();
        };
        read_database(&db)
    }
}

/// Resolved column names for the recognized provider table. Only names from
/// [`COLUMN_GROUPS`] can appear here.
struct Columns {
    id: Option<String>,
    name: Option<String>,
    url: String,
    key: Option<String>,
    protocol: Option<String>,
    models: Option<String>,
    kind: Option<String>,
    headers: Option<String>,
}

const COLUMN_GROUPS: [(&[&str], &str); 8] = [
    (&["id", "provider_id", "uuid"], "id"),
    (&["name", "label", "title", "display_name"], "name"),
    (
        &["base_url", "api_base", "endpoint_url", "endpoint", "url"],
        "url",
    ),
    (&["api_key", "key", "token", "access_token"], "key"),
    (
        &[
            "api_format",
            "protocol",
            "api_mode",
            "wire_api",
            "wire_format",
        ],
        "protocol",
    ),
    (&["models", "model", "model_ids"], "models"),
    (&["provider_type", "auth_type", "type", "kind"], "kind"),
    (&["custom_headers", "headers", "http_headers"], "headers"),
];

fn read_database(path: &Path) -> SourceRead {
    let connection = match open_sqlite_read_only(path) {
        Ok(connection) => connection,
        Err(code) => return SourceRead::error(code),
    };
    let fingerprint = fingerprint_file(Some(path), "alma:db");

    let Some((table, columns)) = detect_table(&connection) else {
        return SourceRead {
            state: SourceState::Partial,
            notices: vec![codes::SOURCE_SCHEMA_UNSUPPORTED],
            ..SourceRead::default()
        };
    };

    let sql = select_sql(&table, &columns);
    let Ok(mut statement) = connection.prepare(&sql) else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };
    let Ok(mut rows) = statement.query([]) else {
        return SourceRead::error(codes::SOURCE_SCHEMA_UNSUPPORTED);
    };

    let mut read = SourceRead {
        state: SourceState::Ready,
        ..SourceRead::default()
    };
    let mut skipped = 0usize;
    while let Ok(Some(row)) = rows.next() {
        if read.candidates.len() >= MAX_CANDIDATES_PER_SOURCE || read.candidates.len() >= MAX_ROWS {
            break;
        }
        let candidate = candidate_from_row(row, &columns, &fingerprint, &table);
        match candidate {
            Some(candidate) => read.candidates.push(candidate),
            None => skipped += 1,
        }
    }
    if skipped > 0 {
        read.state = SourceState::Partial;
        read.notices.push(codes::SOURCE_SCHEMA_UNSUPPORTED);
    }
    read
}

fn detect_table(connection: &Connection) -> Option<(String, Columns)> {
    for table in TABLE_CANDIDATES {
        let exists = connection
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name = ?1 LIMIT 1",
                [table],
                |_| Ok(()),
            )
            .is_ok();
        if !exists {
            continue;
        }
        let Some(names) = table_columns(connection, table) else {
            continue;
        };
        if let Some(columns) = resolve_columns(&names) {
            return Some((table.to_owned(), columns));
        }
    }
    None
}

fn table_columns(connection: &Connection, table: &str) -> Option<Vec<String>> {
    let sql = format!("PRAGMA table_info({})", quote_identifier(table));
    let mut statement = connection.prepare(&sql).ok()?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

fn resolve_columns(names: &[String]) -> Option<Columns> {
    let pick = |group: &str| {
        names.iter().find_map(|name| {
            let lower = name.to_ascii_lowercase();
            COLUMN_GROUPS
                .iter()
                .find(|(aliases, key)| *key == group && aliases.contains(&lower.as_str()))
                .map(|_| name.clone())
        })
    };
    Some(Columns {
        id: pick("id"),
        name: pick("name"),
        // A provider row without an endpoint cannot be imported; the table
        // must at least expose one of the known URL column names.
        url: pick("url")?,
        key: pick("key"),
        protocol: pick("protocol"),
        models: pick("models"),
        kind: pick("kind"),
        headers: pick("headers"),
    })
}

fn select_sql(table: &str, columns: &Columns) -> String {
    let mut selected = Vec::new();
    for column in [
        columns.id.as_ref(),
        columns.name.as_ref(),
        Some(&columns.url),
        columns.key.as_ref(),
        columns.protocol.as_ref(),
        columns.models.as_ref(),
        columns.kind.as_ref(),
        columns.headers.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        selected.push(quote_identifier(column));
    }
    format!(
        "SELECT {} FROM {} LIMIT {MAX_ROWS}",
        selected.join(", "),
        quote_identifier(table)
    )
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

#[allow(clippy::too_many_lines, clippy::single_match_else)]
fn candidate_from_row(
    row: &rusqlite::Row<'_>,
    columns: &Columns,
    fingerprint: &str,
    table: &str,
) -> Option<RawCandidate> {
    let mut index = 0usize;
    let mut next = |column: Option<&String>| {
        column?;
        let value = cell(row, index);
        index += 1;
        value
    };
    let id = next(columns.id.as_ref());
    let name = next(columns.name.as_ref());
    let base_url = next(Some(&columns.url)).unwrap_or_default();
    let key = next(columns.key.as_ref());
    let protocol_text = next(columns.protocol.as_ref());
    let models_text = next(columns.models.as_ref());
    let kind_text = next(columns.kind.as_ref());
    let headers = next(columns.headers.as_ref());

    let base_url = base_url.trim().to_owned();
    let key = key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let kind = kind_text
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let oauth_only = kind.contains("oauth")
        || kind.contains("subscription")
        || kind.contains("login")
        || kind.contains("sso");
    if base_url.is_empty() && !oauth_only {
        return None;
    }

    let protocol = match protocol_text.as_deref().map(str::trim) {
        None | Some("") => WireProtocol::OpenAiCompatible,
        Some(value) => protocol_from_text(value),
    };
    let has_headers = headers
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !matches!(value, "" | "{}" | "[]" | "null"));

    let row_id = id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(|| "row".to_owned(), str::to_owned);
    let display_name = name
        .as_deref()
        .and_then(clean_label)
        .or_else(|| id.as_deref().and_then(clean_label))
        .unwrap_or_else(|| "Alma".to_owned());

    let source_fingerprint = fingerprint_parts(&[
        fingerprint,
        table,
        &row_id,
        &base_url,
        &kind,
        protocol_text.as_deref().unwrap_or(""),
    ]);
    let mut candidate = RawCandidate {
        source_id: SOURCE_ID,
        source_ref: format!("alma:{table}:{row_id}"),
        agent_kind: "alma",
        display_name,
        base_url,
        protocol,
        agent_wire_mode: protocol_text
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        api_key_header: Some(protocol_header(protocol).to_owned()),
        credential: key.map(CredentialValue::new),
        credential_state: if oauth_only {
            CredentialState::NotApplicable
        } else if key.is_some() {
            CredentialState::Present
        } else {
            CredentialState::Missing
        },
        models: clean_models(models_from_text(models_text.as_deref())),
        unsupported_fields: Vec::new(),
        warnings: Vec::new(),
        status_hint: None,
        reason_code: None,
        source_fingerprint,
    };

    if oauth_only {
        candidate.status_hint = Some(CandidateStatus::OauthOnly);
        candidate.reason_code = Some(codes::SUBSCRIPTION_ONLY);
        return Some(candidate);
    }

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
    if candidate.protocol == WireProtocol::Unknown && candidate.status_hint.is_none() {
        candidate.status_hint = Some(CandidateStatus::Unsupported);
        candidate.reason_code = Some(codes::PROTOCOL_UNSUPPORTED);
    }
    if has_headers {
        candidate.unsupported_fields.push("headers".to_owned());
        if candidate.status_hint.is_none() {
            candidate.status_hint = Some(CandidateStatus::RequiresReview);
            candidate.reason_code = Some(codes::CUSTOM_HEADERS_UNSUPPORTED);
        }
    }
    if candidate.credential.is_none() && candidate.status_hint.is_none() {
        candidate.status_hint = Some(CandidateStatus::MissingCredential);
        candidate.reason_code = Some(codes::CREDENTIAL_MISSING);
    }
    Some(candidate)
}

fn cell(row: &rusqlite::Row<'_>, index: usize) -> Option<String> {
    use rusqlite::types::ValueRef;
    match row.get_ref(index).ok()? {
        ValueRef::Text(bytes) => {
            (bytes.len() <= MAX_ROW_BYTES).then(|| String::from_utf8_lossy(bytes).into_owned())
        }
        ValueRef::Integer(value) => Some(value.to_string()),
        ValueRef::Real(value) => Some(value.to_string()),
        _ => None,
    }
}

fn protocol_from_text(value: &str) -> WireProtocol {
    let value = value.to_ascii_lowercase();
    if value.contains("anthropic") || value.contains("claude") || value.contains("messages") {
        WireProtocol::Anthropic
    } else if value.contains("gemini") || value.contains("google") || value.contains("vertex") {
        WireProtocol::GoogleAi
    } else if value.contains("openai")
        || value.contains("gpt")
        || value.contains("chat")
        || value.contains("responses")
        || value.contains("compatible")
    {
        WireProtocol::OpenAiCompatible
    } else {
        WireProtocol::Unknown
    }
}

fn protocol_header(protocol: WireProtocol) -> &'static str {
    match protocol {
        WireProtocol::Anthropic => "x-api-key",
        WireProtocol::GoogleAi => "x-goog-api-key",
        WireProtocol::OpenAiCompatible | WireProtocol::Unknown => "Authorization",
    }
}

fn models_from_text(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    if raw.len() > MAX_ROW_BYTES {
        return Vec::new();
    }
    if raw.starts_with('[') || raw.starts_with('{') {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        return match value {
            Value::Array(items) => items
                .into_iter()
                .filter_map(|item| match item {
                    Value::String(model) => Some(model),
                    Value::Object(mut object) => object
                        .remove("id")
                        .or_else(|| object.remove("name"))
                        .and_then(|value| value.as_str().map(str::to_owned)),
                    _ => None,
                })
                .collect(),
            Value::Object(object) => object.keys().cloned().collect(),
            _ => Vec::new(),
        };
    }
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-alma-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join("alma")).expect("dir");
        dir
    }

    fn resolver(home: &std::path::Path) -> PathResolver {
        // Windows: `%APPDATA%`; other platforms: the config home.
        PathResolver::new(
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
        )
    }

    fn seed(path: &Path, sql: &str) {
        let connection = Connection::open(path).expect("create db");
        connection.execute_batch(sql).expect("seed");
    }

    #[test]
    fn recognized_provider_rows_are_normalized_without_writing_the_database() {
        let home = temp_home("rows");
        let db = home.join("alma").join("chat_threads.db");
        seed(
            &db,
            "CREATE TABLE providers (
                id TEXT, name TEXT, base_url TEXT, api_key TEXT,
                api_format TEXT, models TEXT, provider_type TEXT, headers TEXT
             );
             INSERT INTO providers VALUES
               ('1','Relay','https://relay.example.com/v1','fixture-secret','openai-compatible','[\"relay-1\",\"relay-2\"]','api',NULL),
               ('2','Claude','https://claude.example.com','fixture-secret','anthropic',NULL,'api','{\"X-Org\":\"fixture\"}'),
               ('3','Copilot',NULL,NULL,NULL,NULL,'oauth',NULL);",
        );
        let before = std::fs::read(&db).expect("before");
        let read = AlmaSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Ready);
        assert_eq!(read.candidates.len(), 3);
        let relay = read
            .candidates
            .iter()
            .find(|candidate| candidate.display_name == "Relay")
            .expect("relay");
        assert_eq!(relay.protocol, WireProtocol::OpenAiCompatible);
        assert_eq!(relay.models, vec!["relay-1", "relay-2"]);
        assert!(relay.credential.is_some());
        let claude = read
            .candidates
            .iter()
            .find(|candidate| candidate.display_name == "Claude")
            .expect("claude");
        assert_eq!(claude.status_hint, Some(CandidateStatus::RequiresReview));
        assert_eq!(claude.reason_code, Some(codes::CUSTOM_HEADERS_UNSUPPORTED));
        let copilot = read
            .candidates
            .iter()
            .find(|candidate| candidate.display_name == "Copilot")
            .expect("copilot");
        assert_eq!(copilot.status_hint, Some(CandidateStatus::OauthOnly));
        assert!(copilot.credential.is_none());
        assert_eq!(std::fs::read(&db).expect("after"), before);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn local_endpoints_require_review_and_missing_keys_are_explained() {
        let home = temp_home("review");
        let db = home.join("alma").join("chat_threads.db");
        seed(
            &db,
            "CREATE TABLE providers (id TEXT, name TEXT, base_url TEXT, api_key TEXT);
             INSERT INTO providers VALUES ('1','Local','http://127.0.0.1:8080',NULL);",
        );
        let read = AlmaSource.read(&resolver(&home));
        let candidate = &read.candidates[0];
        assert_eq!(candidate.status_hint, Some(CandidateStatus::RequiresReview));
        assert_eq!(candidate.reason_code, Some(codes::LOCAL_PROXY_ENDPOINT));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn an_unrecognized_schema_is_reported_not_guessed() {
        let home = temp_home("schema");
        let db = home.join("alma").join("chat_threads.db");
        seed(
            &db,
            "CREATE TABLE providers (id TEXT, name TEXT);
             INSERT INTO providers VALUES ('1','Mystery');",
        );
        let read = AlmaSource.read(&resolver(&home));
        assert_eq!(read.state, SourceState::Partial);
        assert!(read.notices.contains(&codes::SOURCE_SCHEMA_UNSUPPORTED));
        assert!(read.candidates.is_empty());
        let _ = std::fs::remove_dir_all(home);
    }
}
