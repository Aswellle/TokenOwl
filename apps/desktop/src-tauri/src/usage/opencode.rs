//! `OpenCode` local usage source.
//!
//! `OpenCode` 2.x keeps its sessions in a SQLite database inside its XDG data
//! directory — `~/.local/share/opencode` on every platform it supports —
//! named `opencode.db` for stable channels or `opencode-<channel>.db` for
//! pre-release ones. Assistant messages are rows of `session_message` with
//! `type = 'assistant'`; the row's `data` JSON carries `tokens`
//! (`input`, `output`, `reasoning`, `cache.read`, `cache.write`), the
//! `model` reference, and `time.created` as epoch milliseconds.
//!
//! The same JSON also holds the message `content`, `error`, and credential
//! ids. Only the fields named above are read into an event; nothing else is
//! interpreted, and the database is opened read-only.
//!
//! These shapes were checked against the v2.7.0 sources
//! (`packages/core/src/session/sql.ts`,
//! `packages/schema/src/{session-message,token-usage}.ts`,
//! `packages/cli/src/database-path.ts`, `packages/util/src/global-roots.ts`),
//! not against a real installation: `OpenCode` keeps no session database on the
//! development machine, which the source list states honestly. A database
//! from the 1.x line has a different schema and is reported, not guessed at.

use super::{LocalUsageEvent, ScanCursor, ScanOutcome, file_label, fnv1a64};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SOURCE_ID: &str = "opencode";

/// The single directory this source may ever read. `OpenCode` roots it at
/// `$XDG_DATA_HOME` when that is an absolute path, else at `~/.local/share`.
pub fn source_directory(home: &Path) -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        Some(xdg) => xdg.join("opencode"),
        None => home.join(".local").join("share").join("opencode"),
    }
}

/// Scans the `OpenCode` data directory under `home`.
pub fn scan(home: &Path, cursors: &[ScanCursor]) -> ScanOutcome {
    scan_directory(&source_directory(home), cursors)
}

/// The one cursor this source keeps. `offset` is the newest `time_created`
/// (epoch milliseconds) whose rows a scan has read; `signature` and `anchor`
/// stay empty because nothing here is keyed on file content.
const CURSOR_ID: &str = "opencode:session_message";

/// Rows are re-read this far behind the cursor: a message row is created
/// before its response completes, and its tokens are written later.
const OVERLAP_MILLIS: i64 = 24 * 60 * 60 * 1000;

/// Upper bound on rows read per scan and per database; a larger backlog
/// continues on the next tick instead of stalling this one.
const MAX_ROWS_PER_SCAN: usize = 5_000;

/// Event identities already handed to the store, keyed to the row's
/// `time_created`: a re-read row is skipped instead of being parsed again
/// every tick, and entries older than the next scan's window are dropped.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct TailState {
    seen: BTreeMap<String, i64>,
}

/// Scans every `OpenCode` database in `directory`.
pub fn scan_directory(directory: &Path, cursors: &[ScanCursor]) -> ScanOutcome {
    scan_directory_capped(directory, cursors, MAX_ROWS_PER_SCAN)
}

fn scan_directory_capped(directory: &Path, cursors: &[ScanCursor], max_rows: usize) -> ScanOutcome {
    let mut outcome = ScanOutcome {
        source_id: SOURCE_ID.to_owned(),
        scanned_files: 0,
        events: Vec::new(),
        cursors: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    // An absent directory means OpenCode is not installed: an empty scan,
    // not an error.
    let databases = collect_databases(directory);
    if databases.is_empty() {
        return outcome;
    }
    let cursor = cursors.iter().find(|cursor| cursor.file_id == CURSOR_ID);
    let high_water = cursor.map_or(0, |cursor| i64::try_from(cursor.offset).unwrap_or(i64::MAX));
    let state = cursor
        .and_then(|cursor| cursor.tail_state.as_deref())
        .and_then(|state| serde_json::from_str::<TailState>(state).ok())
        .unwrap_or_default();
    let mut seen: BTreeMap<String, i64> = state.seen;

    let since = high_water.saturating_sub(OVERLAP_MILLIS);
    let mut newest = high_water;
    let mut capped_at: Option<i64> = None;
    for database in databases {
        match scan_database(&database, since, max_rows, &mut seen, &mut outcome) {
            Ok(progress) => {
                outcome.scanned_files += 1;
                newest = newest.max(progress.newest);
                if progress.capped {
                    // Rows older than this database's last read row may still
                    // be waiting in another database: the cursor must not
                    // move past them.
                    capped_at =
                        Some(capped_at.map_or(progress.newest, |at| at.min(progress.newest)));
                }
            }
            Err(reason) => {
                outcome
                    .errors
                    .push(format!("{}: {reason}", file_label(&database)));
            }
        }
    }
    let high_water = capped_at.unwrap_or(newest);
    // Rows at or before the next scan's lower bound are never read again,
    // so their identities are no longer needed.
    seen.retain(|_, at| *at > high_water.saturating_sub(OVERLAP_MILLIS));
    outcome.cursors.push(ScanCursor {
        file_id: CURSOR_ID.to_owned(),
        offset: u64::try_from(high_water).unwrap_or(0),
        signature: String::new(),
        anchor: String::new(),
        tail_state: serde_json::to_string(&TailState { seen }).ok(),
    });
    outcome
}

/// Every `OpenCode` database directly inside the directory: regular files
/// named `opencode.db` or `opencode-<channel>.db`. Symlinks are refused, and
/// SQLite's `-wal`/`-shm` sidecars never match.
fn collect_databases(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut databases: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .filter(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            name == "opencode.db"
                || (name.starts_with("opencode-")
                    && Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("db")))
        })
        .collect();
    databases.sort();
    databases
}

struct Progress {
    /// The newest `time_created` among the rows read.
    newest: i64,
    /// The per-scan row cap was reached; older rows may remain.
    capped: bool,
}

fn scan_database(
    database: &Path,
    since: i64,
    max_rows: usize,
    seen: &mut BTreeMap<String, i64>,
    outcome: &mut ScanOutcome,
) -> Result<Progress, String> {
    let connection = crate::importers::sources::open_sqlite_read_only(database)?;
    let mut statement = connection
        .prepare(
            "SELECT id, session_id, time_created, data
               FROM session_message
              WHERE type = 'assistant' AND time_created >= ?1
              ORDER BY time_created, id
              LIMIT ?2",
        )
        .map_err(|error| format!("session_message is not readable ({error})"))?;
    // Rows already handed to the store come back inside the window and are
    // skipped below; they must not spend the cap, or a window holding more
    // remembered rows than the cap would never let the scan advance.
    let limit = i64::try_from(max_rows.saturating_add(seen.len())).unwrap_or(i64::MAX);
    let rows = statement
        .query_map([since, limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|error| format!("session_message is not readable ({error})"))?;
    let mut progress = Progress {
        newest: since,
        capped: false,
    };
    let mut read = 0usize;
    for row in rows {
        let (id, session_id, time_created, data) =
            row.map_err(|error| format!("session_message row is not readable ({error})"))?;
        let created = time_created.unwrap_or(since);
        progress.newest = progress.newest.max(created);
        if seen.contains_key(&id) {
            continue;
        }
        read += 1;
        if read == max_rows {
            progress.capped = true;
        }
        let event = data
            .as_deref()
            .and_then(|data| parse_message(data, &id, session_id.as_deref(), time_created));
        if let Some(event) = event {
            seen.insert(id, created);
            outcome.events.push(event);
        }
    }
    Ok(progress)
}

/// One assistant message's usage. A row whose response has not completed
/// (`tokens` absent) or that carries no tokens at all is not a usage
/// observation. `reasoning` tokens have no column of their own here and are
/// not folded into output; `cost` is `OpenCode`'s own estimate from its price
/// catalog, not a provider figure, so it is deliberately not carried over.
fn parse_message(
    data: &str,
    id: &str,
    session_id: Option<&str>,
    time_created: Option<i64>,
) -> Option<LocalUsageEvent> {
    let value: Value = serde_json::from_str(data).ok()?;
    let tokens = value.get("tokens")?;
    let cache = tokens.get("cache");
    let input_tokens = count(tokens.get("input"));
    let output_tokens = count(tokens.get("output"));
    let cache_read_tokens = count(cache.and_then(|cache| cache.get("read")));
    let cache_write_tokens = count(cache.and_then(|cache| cache.get("write")));
    if [
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    ]
    .into_iter()
    .flatten()
    .all(|value| value == 0)
    {
        return None;
    }
    // `time_created` (the row) and `time.created` (the JSON) are the same
    // instant in OpenCode's writer; the row is authoritative when both exist.
    let created = time_created.or_else(|| {
        whole_number(value.get("time")?.get("created")?)?
            .parse::<i64>()
            .ok()
    })?;
    let occurred_at = chrono::DateTime::from_timestamp_millis(created)?
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let model = value
        .get("model")
        .and_then(|model| model.as_object())
        .and_then(|model| {
            let id = model.get("id")?.as_str()?;
            Some(match model.get("providerID").and_then(Value::as_str) {
                Some(provider) => format!("{provider}/{id}"),
                None => id.to_owned(),
            })
        });
    Some(LocalUsageEvent {
        source_event_id: format!("{:016x}", fnv1a64(id.as_bytes())),
        occurred_at,
        session_id: session_id.map(str::to_owned),
        model,
        // OpenCode's session directory is the user's real path; it never
        // persists, and neither does anything else from the row.
        project_ref: None,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost_estimate: None,
    })
}

/// A non-negative whole number as `OpenCode` writes it: a JSON integer, or a
/// float that happens to be integral (the schema allows `Finite`). Anything
/// else — negative, fractional, not a number — is not a count. The value
/// travels as text, so no float-to-integer cast is involved.
fn whole_number(value: &Value) -> Option<String> {
    let number = value.as_number()?;
    if let Some(integer) = number.as_u64() {
        return Some(integer.to_string());
    }
    number.as_f64().and_then(|float| {
        (float.is_finite() && float >= 0.0 && float.fract() == 0.0).then(|| format!("{float:.0}"))
    })
}

fn count(value: Option<&Value>) -> Option<u64> {
    whole_number(value?).and_then(|text| text.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// 2026-11-11T12:26:40Z, in epoch milliseconds.
    const T0: i64 = 1_794_400_000_000;

    /// The v2.7.0 `session_message` columns the reader touches.
    fn fixture_schema(connection: &Connection) -> rusqlite::Result<()> {
        connection.execute_batch(
            "CREATE TABLE session_message (
                id TEXT PRIMARY KEY NOT NULL,
                session_id TEXT NOT NULL,
                type TEXT NOT NULL,
                seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE INDEX session_message_time_created_idx ON session_message(time_created);",
        )
    }

    fn directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "tokenowl-opencode-{name}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(4)
        ))
    }

    /// An assistant row as `OpenCode` 2.x writes it: the encoded message
    /// without `type`/`id` (those are columns), timestamps in epoch
    /// milliseconds, and the content the reader must never carry over.
    fn assistant_row(created: i64, tokens: Option<&str>) -> String {
        let tokens = tokens.unwrap_or("");
        format!(
            r#"{{"agent":"build","model":{{"id":"gpt-5.2","providerID":"openai"}},"credentialID":"cred_secret_marker","content":[{{"type":"text","text":"PROMPT_MARKER_REPLY_TEXT"}}],{tokens}"finish":"stop","error":{{"message":"PROMPT_MARKER_ERROR"}},"time":{{"created":{created}}}}}"#
        )
    }

    const TOKENS_A: &str = r#""cost":0.0123,"tokens":{"input":1200,"output":450,"reasoning":80,"cache":{"read":300,"write":25}},"#;

    fn insert(
        connection: &Connection,
        id: &str,
        session: &str,
        kind: &str,
        created: i64,
        data: &str,
    ) {
        connection
            .execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4, ?5)",
                rusqlite::params![id, session, kind, created, data],
            )
            .expect("insert");
    }

    fn create_database(path: &Path, seed: impl FnOnce(&Connection)) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let connection = Connection::open(path).expect("create db");
        seed(&connection);
    }

    fn digest(path: &Path) -> String {
        format!("{:016x}", fnv1a64(&std::fs::read(path).expect("read db")))
    }

    #[test]
    fn reads_assistant_usage_and_nothing_else_without_touching_the_database() {
        let dir = directory("basic");
        let database = dir.join("opencode.db");
        create_database(&database, |connection| {
            fixture_schema(connection).expect("schema");
            insert(
                connection,
                "msg_u1",
                "ses_1",
                "user",
                T0,
                r#"{"time":{"created":1}}"#,
            );
            insert(
                connection,
                "msg_a1",
                "ses_1",
                "assistant",
                T0 + 1_000,
                &assistant_row(T0 + 1_000, Some(TOKENS_A)),
            );
            // A response still streaming: no tokens yet.
            insert(
                connection,
                "msg_a2",
                "ses_1",
                "assistant",
                T0 + 2_000,
                &assistant_row(T0 + 2_000, None),
            );
            // A completed response that reported no tokens at all.
            insert(
                connection,
                "msg_a3",
                "ses_2",
                "assistant",
                T0 + 3_000,
                &assistant_row(
                    T0 + 3_000,
                    Some(
                        r#""tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"#,
                    ),
                ),
            );
        });
        let before = digest(&database);

        let outcome = scan_directory(&dir, &[]);
        assert_eq!(outcome.events.len(), 1, "one usage observation");
        assert_eq!(outcome.scanned_files, 1);
        assert_eq!(outcome.errors, Vec::<String>::new());
        let event = &outcome.events[0];
        assert_eq!(
            event.source_event_id,
            format!("{:016x}", fnv1a64(b"msg_a1"))
        );
        assert_eq!(event.session_id.as_deref(), Some("ses_1"));
        assert_eq!(event.model.as_deref(), Some("openai/gpt-5.2"));
        assert_eq!(event.input_tokens, Some(1_200));
        assert_eq!(event.output_tokens, Some(450));
        assert_eq!(event.cache_read_tokens, Some(300));
        assert_eq!(event.cache_write_tokens, Some(25));
        assert_eq!(event.occurred_at, "2026-11-11T12:26:41.000Z");
        assert!(
            event.cost_estimate.is_none(),
            "OpenCode's catalog estimate is not a provider cost"
        );
        assert!(event.project_ref.is_none());
        let serialized = serde_json::to_string(&outcome.events).expect("serialize");
        for marker in ["PROMPT_MARKER", "cred_secret", "content", "error"] {
            assert!(
                !serialized.contains(marker),
                "{marker} leaked into an event"
            );
        }
        assert_eq!(
            digest(&database),
            before,
            "the database is read, never written"
        );
        assert_eq!(outcome.cursors.len(), 1);
        assert_eq!(outcome.cursors[0].file_id, CURSOR_ID);
        assert_eq!(
            outcome.cursors[0].offset,
            u64::try_from(T0 + 3_000).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_absent_installation_scans_to_nothing() {
        let outcome = scan_directory(&directory("absent"), &[]);
        assert_eq!(outcome.events, Vec::new());
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(outcome.scanned_files, 0);
        assert_eq!(outcome.cursors, Vec::new());
    }

    /// Re-reading the overlap window is the price of late-written tokens;
    /// rows already handed to the store are remembered in the cursor and
    /// skipped, so a quiet database yields nothing on the next tick.
    #[test]
    fn a_resumed_scan_emits_only_new_or_newly_completed_messages() {
        let dir = directory("resume");
        let database = dir.join("opencode.db");
        create_database(&database, |connection| {
            fixture_schema(connection).expect("schema");
            insert(
                connection,
                "msg_a1",
                "ses_1",
                "assistant",
                T0,
                &assistant_row(T0, Some(TOKENS_A)),
            );
            insert(
                connection,
                "msg_a2",
                "ses_1",
                "assistant",
                T0 + 1_000,
                &assistant_row(T0 + 1_000, None),
            );
        });
        let first = scan_directory(&dir, &[]);
        assert_eq!(first.events.len(), 1);
        let second = scan_directory(&dir, &first.cursors);
        assert_eq!(
            second.events,
            Vec::new(),
            "nothing changed, nothing re-emitted"
        );

        let connection = Connection::open(&database).expect("open");
        // The streaming response completes after the first scan.
        connection
            .execute(
                "UPDATE session_message SET data = ?1 WHERE id = 'msg_a2'",
                [assistant_row(T0 + 1_000, Some(r#""tokens":{"input":100,"output":50,"reasoning":0,"cache":{"read":20,"write":0}},"#))],
            )
            .expect("complete");
        insert(
            &connection,
            "msg_a3",
            "ses_2",
            "assistant",
            T0 + 60_000,
            &assistant_row(T0 + 60_000, Some(TOKENS_A)),
        );
        drop(connection);
        let third = scan_directory(&dir, &second.cursors);
        assert_eq!(third.events.len(), 2, "the completed and the new message");
        assert_eq!(
            third.events[0].source_event_id,
            format!("{:016x}", fnv1a64(b"msg_a2"))
        );
        assert_eq!(third.events[0].input_tokens, Some(100));
        assert_eq!(
            third.events[1].source_event_id,
            format!("{:016x}", fnv1a64(b"msg_a3"))
        );
        assert_eq!(
            third.cursors[0].offset,
            u64::try_from(T0 + 60_000).unwrap(),
            "the cursor moves to the newest row read"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_channel_database_is_read_and_a_v1_schema_is_reported() {
        let dir = directory("channels");
        create_database(&dir.join("opencode.db"), |connection| {
            fixture_schema(connection).expect("schema");
            insert(
                connection,
                "msg_stable",
                "ses_1",
                "assistant",
                T0,
                &assistant_row(T0, Some(TOKENS_A)),
            );
        });
        create_database(&dir.join("opencode-beta.db"), |connection| {
            fixture_schema(connection).expect("schema");
            insert(
                connection,
                "msg_beta",
                "ses_2",
                "assistant",
                T0 + 5_000,
                &assistant_row(T0 + 5_000, Some(TOKENS_A)),
            );
        });
        // A 1.x database at the same location: different tables entirely.
        create_database(&dir.join("opencode-custom.db"), |connection| {
            connection
                .execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, data TEXT);")
                .expect("v1 schema");
        });
        std::fs::write(dir.join("opencode.db-wal"), [0u8; 32]).expect("sidecar");
        std::fs::write(dir.join("other.db"), [0u8; 32]).expect("unrelated");

        let outcome = scan_directory(&dir, &[]);
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(
            outcome.scanned_files, 2,
            "the sidecar and the unrelated file are not databases of this source"
        );
        assert_eq!(
            outcome.errors.len(),
            1,
            "the 1.x database is reported by name"
        );
        assert!(outcome.errors[0].starts_with("opencode-custom.db: "));
        assert!(outcome.errors[0].contains("session_message"));
        assert_eq!(
            outcome.cursors[0].offset,
            u64::try_from(T0 + 5_000).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A large backlog is read in bounded slices; the cursor never moves
    /// past rows that were not read yet.
    #[test]
    fn a_backlog_larger_than_the_cap_continues_on_the_next_scan() {
        let dir = directory("cap");
        create_database(&dir.join("opencode.db"), |connection| {
            fixture_schema(connection).expect("schema");
            for index in 0..5 {
                let id = format!("msg_{index}");
                let created = T0 + index * 1_000;
                insert(
                    connection,
                    &id,
                    "ses",
                    "assistant",
                    created,
                    &assistant_row(created, Some(TOKENS_A)),
                );
            }
        });
        let first = scan_directory_capped(&dir, &[], 2);
        assert_eq!(first.events.len(), 2);
        assert_eq!(first.cursors[0].offset, u64::try_from(T0 + 1_000).unwrap());
        let second = scan_directory_capped(&dir, &first.cursors, 2);
        assert_eq!(second.events.len(), 2);
        let third = scan_directory_capped(&dir, &second.cursors, 2);
        assert_eq!(third.events.len(), 1);
        let fourth = scan_directory_capped(&dir, &third.cursors, 2);
        assert_eq!(fourth.events, Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A WAL-mode database is the real shape (`OpenCode` sets
    /// `journal_mode = WAL`); reading it must leave no trace.
    #[test]
    fn a_wal_mode_database_is_left_untouched() {
        let dir = directory("wal");
        let database = dir.join("opencode.db");
        std::fs::create_dir_all(&dir).expect("dir");
        {
            let connection = Connection::open(&database).expect("open");
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .expect("wal");
            fixture_schema(&connection).expect("schema");
            insert(
                &connection,
                "msg_a1",
                "ses_1",
                "assistant",
                T0,
                &assistant_row(T0, Some(TOKENS_A)),
            );
        }
        let before = digest(&database);
        let outcome = scan_directory(&dir, &[]);
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(digest(&database), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
