//! Claude Code local usage source.
//!
//! Claude Code appends one JSON object per line to
//! `~/.claude/projects/<encoded-project>/<session-uuid>.jsonl`. Assistant
//! lines carry `message.usage` with the four token counters and a per-line
//! `uuid` that serves as the dedup identity. Schema verified against a real
//! 2026-11 installation; unknown lines are skipped, never guessed at.

use super::{LocalUsageEvent, ScanCursor, ScanOutcome, fnv1a64, scan_jsonl_file};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const SOURCE_ID: &str = "claude-code";

/// The single directory this source may ever read.
pub fn source_directory(home: &Path) -> PathBuf {
    home.join(".claude").join("projects")
}

/// Scans every `*.jsonl` under the source directory, resuming from the
/// matching cursor for each file. `events` are new records only; re-running
/// the scan without new data yields nothing (idempotent), and the returned
/// cursors let the next scan skip already-read bytes.
pub fn scan(home: &Path, cursors: &[ScanCursor]) -> ScanOutcome {
    let mut outcome = ScanOutcome {
        source_id: SOURCE_ID.to_owned(),
        scanned_files: 0,
        events: Vec::new(),
        cursors: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    let directory = source_directory(home);
    // An absent directory means Claude Code is not installed: an empty
    // scan, not an error.
    let files = collect_jsonl_files(&directory);
    for file in files {
        scan_file(&file, cursors, &mut outcome);
    }
    outcome
}

fn collect_jsonl_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // Refuse to follow symlinks out of the allowed tree.
                if path.is_symlink() {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn scan_file(file: &Path, cursors: &[ScanCursor], outcome: &mut ScanOutcome) {
    let project_ref = file
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let mut events = Vec::new();
    scan_jsonl_file(file, cursors, outcome, |line, _offset| {
        if let Some(event) = parse_line(line, project_ref.as_deref()) {
            events.push(event);
        }
    });
    outcome.events.extend(events);
}

/// Parses one JSONL line into an event. Only assistant lines carrying a
/// usage object qualify; everything else (user prompts, tool results,
/// summaries) is skipped without being interpreted.
fn parse_line(line: &str, project_ref: Option<&str>) -> Option<LocalUsageEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "assistant" {
        return None;
    }
    let message = value.get("message")?.as_object()?;
    let usage = message.get("usage")?.as_object()?;
    let uuid = value.get("uuid")?.as_str()?;
    let number = |key: &str| usage.get(key).and_then(Value::as_u64);
    let event = LocalUsageEvent {
        source_event_id: format!("{:016x}", fnv1a64(uuid.as_bytes())),
        occurred_at: value.get("timestamp")?.as_str()?.to_owned(),
        session_id: value
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model: message
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        project_ref: project_ref.map(str::to_owned),
        input_tokens: number("input_tokens"),
        output_tokens: number("output_tokens"),
        cache_read_tokens: number("cache_read_input_tokens"),
        cache_write_tokens: number("cache_creation_input_tokens"),
        cost_estimate: None,
    };
    // A record without any counter or timestamp is not a usage observation.
    if event.input_tokens.is_none()
        && event.output_tokens.is_none()
        && event.cache_read_tokens.is_none()
        && event.cache_write_tokens.is_none()
    {
        return None;
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_SHAPED_LINE: &str = r#"{"parentUuid":null,"isSidechain":false,"userType":"external","cwd":"D:\\AI\\TokenOwl","sessionId":"s-1","version":"2.0.76","type":"assistant","message":{"id":"msg_01","model":"deepseek-v4.1-flash","role":"assistant","content":[{"type":"text","text":"..."}],"stop_reason":null,"usage":{"input_tokens":32029,"cache_creation_input_tokens":5,"cache_read_input_tokens":384,"output_tokens":1155}},"uuid":"u-abc","timestamp":"2026-10-18T18:41:37.650Z"}"#;
    const USER_LINE: &str = r#"{"type":"user","sessionId":"s-1","message":{"role":"user","content":"the prompt text stays unread"},"uuid":"u-1","timestamp":"2026-10-18T18:40:00.000Z"}"#;

    #[test]
    fn parses_an_assistant_usage_line_without_touching_content() {
        let event = parse_line(REAL_SHAPED_LINE, Some("D--AI-TokenOwl")).expect("event");
        assert_eq!(event.source_event_id, format!("{:016x}", fnv1a64(b"u-abc")));
        assert_eq!(event.session_id.as_deref(), Some("s-1"));
        assert_eq!(event.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(event.input_tokens, Some(32_029));
        assert_eq!(event.output_tokens, Some(1_155));
        assert_eq!(event.cache_read_tokens, Some(384));
        assert_eq!(event.cache_write_tokens, Some(5));
        assert_eq!(event.project_ref.as_deref(), Some("D--AI-TokenOwl"));
        assert!(event.cost_estimate.is_none(), "no local price table exists");
    }

    #[test]
    fn user_lines_and_usageless_assistant_lines_are_skipped() {
        assert!(parse_line(USER_LINE, None).is_none());
        let empty_usage = r#"{"type":"assistant","message":{"model":"m","usage":{}},"uuid":"u-2","timestamp":"t"}"#;
        assert!(parse_line(empty_usage, None).is_none());
        assert!(parse_line("not json", None).is_none());
    }

    #[test]
    fn scan_is_incremental_and_idempotent_over_a_temp_tree() {
        let home = std::env::temp_dir().join(format!("tokenowl-usage-{}", std::process::id()));
        let project = source_directory(&home).join("D--AI-TokenOwl");
        std::fs::create_dir_all(&project).expect("project dir");
        let file = project.join("session-1.jsonl");
        std::fs::write(&file, format!("{USER_LINE}\n{REAL_SHAPED_LINE}\n")).expect("write");

        let first = scan(&home, &[]);
        assert_eq!(first.events.len(), 1, "only the assistant usage line");
        assert_eq!(first.scanned_files, 1);
        assert_eq!(first.cursors.len(), 1);
        assert_eq!(first.skipped, Vec::<String>::new());

        // Re-scan from the cursor the first scan produced: the same line must
        // not be emitted again.
        let second = scan(&home, &first.cursors);
        assert_eq!(second.events, Vec::new(), "no re-emitted events");
        assert_eq!(second.cursors, first.cursors, "the cursor is unchanged");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn temp_home(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "tokenowl-usage-{name}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(4)
        ))
    }

    fn assistant_line(uuid: &str, input: u32) -> String {
        REAL_SHAPED_LINE
            .replace("\"uuid\":\"u-abc\"", &format!("\"uuid\":\"{uuid}\""))
            .replace(
                "\"input_tokens\":32029",
                &format!("\"input_tokens\":{input}"),
            )
    }

    /// Rotation: the old session file moves aside and a new file takes its
    /// name. The moved file has no cursor and is read whole again, but every
    /// line keeps the uuid-derived identity the store already holds, so the
    /// rotation counts nothing twice.
    #[test]
    fn a_rotated_session_file_keeps_its_event_identities() {
        let home = temp_home("rotate");
        let project = source_directory(&home).join("D--AI-TokenOwl");
        std::fs::create_dir_all(&project).expect("project dir");
        let file = project.join("session-1.jsonl");
        std::fs::write(&file, format!("{}\n", assistant_line("u-a", 100))).expect("write");
        let before = scan(&home, &[]);
        assert_eq!(before.events.len(), 1);

        std::fs::rename(&file, project.join("session-1.archived.jsonl")).expect("rotate");
        std::fs::write(&file, format!("{}\n", assistant_line("u-b", 200))).expect("new file");
        let after = scan(&home, &before.cursors);
        assert_eq!(
            after.events.len(),
            2,
            "the archived file is read whole, the new one too"
        );
        assert_eq!(
            after.events[0], before.events[0],
            "the rotated line keeps its identity"
        );
        assert_ne!(
            after.events[1].source_event_id,
            before.events[0].source_event_id
        );
        assert_eq!(after.cursors.len(), 2, "one cursor per live file");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A delayed write: the line arrives in two pieces. The first scan leaves
    /// it for later; the second picks it up whole, exactly once.
    #[test]
    fn a_line_written_in_two_pieces_is_counted_once_it_completes() {
        let home = temp_home("delayed");
        let project = source_directory(&home).join("D--AI-TokenOwl");
        std::fs::create_dir_all(&project).expect("project dir");
        let file = project.join("session-1.jsonl");
        let line = assistant_line("u-late", 300);
        let (head, tail) = line.split_at(line.len() / 2);
        std::fs::write(&file, head).expect("first half");
        let first = scan(&home, &[]);
        assert_eq!(first.events, Vec::new());
        assert_eq!(first.cursors.len(), 1, "the file is known to the scanner");
        assert_eq!(
            first.cursors[0].offset, 0,
            "but nothing complete was consumed"
        );

        let mut body = std::fs::read_to_string(&file).expect("read");
        body.push_str(tail);
        body.push('\n');
        std::fs::write(&file, body).expect("second half");
        let second = scan(&home, &first.cursors);
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].input_tokens, Some(300));
        let third = scan(&home, &second.cursors);
        assert_eq!(third.events, Vec::new(), "and never again");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A cursor whose file is gone is simply dropped: nothing is emitted and
    /// the next persisted set no longer carries it.
    #[test]
    fn a_cursor_outliving_its_file_is_dropped() {
        let home = temp_home("deleted");
        let project = source_directory(&home).join("D--AI-TokenOwl");
        std::fs::create_dir_all(&project).expect("project dir");
        let file = project.join("session-1.jsonl");
        std::fs::write(&file, format!("{}\n", assistant_line("u-gone", 400))).expect("write");
        let first = scan(&home, &[]);
        assert_eq!(first.cursors.len(), 1);

        std::fs::remove_file(&file).expect("delete");
        let second = scan(&home, &first.cursors);
        assert_eq!(second.events, Vec::new());
        assert_eq!(
            second.cursors,
            Vec::new(),
            "the stale cursor is not carried forward"
        );
        assert_eq!(second.errors, Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The same record written twice (a replayed line, a copied file) yields
    /// two observations with one identity; the store's unique key collapses
    /// them, which is only true because the identity is the record's uuid.
    #[test]
    fn a_replayed_record_keeps_one_identity() {
        let home = temp_home("replay");
        let project = source_directory(&home).join("D--AI-TokenOwl");
        std::fs::create_dir_all(&project).expect("project dir");
        let line = assistant_line("u-dup", 500);
        std::fs::write(project.join("session-1.jsonl"), format!("{line}\n{line}\n"))
            .expect("write");
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2, "the scanner reports what it read");
        assert_eq!(
            outcome.events[0].source_event_id, outcome.events[1].source_event_id,
            "both carry the record's own identity"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_absent_installation_scans_to_nothing() {
        let home =
            std::env::temp_dir().join(format!("tokenowl-usage-absent-{}", std::process::id()));
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events, Vec::new());
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(outcome.scanned_files, 0);
    }
}
