//! Codex CLI local usage source.
//!
//! Codex writes rollout files under `~/.codex/sessions/YYYY/MM/DD/` as JSONL.
//! Every line is `{"timestamp","type","payload",…}`: `session_meta` opens the
//! file (`payload.id` is the thread id and `payload.timestamp` the rollout's
//! own start — the two together identify one rollout; `payload.cwd` is the
//! working directory and never persists here), `turn_context` names the model
//! for the turns that follow (absent before v0.35), and `event_msg` lines with
//! `payload.type == "token_count"` carry usage under `payload.info`, which is
//! `null` when nothing is known yet.
//!
//! `info.last_token_usage` is the provider-reported delta of the most recent
//! response and `info.total_token_usage` the running sum — but not every
//! `token_count` line is new usage. A rate-limit update re-emits the current
//! info unchanged, a context-size estimate rewrites `last` with a local guess,
//! and an unrecoverable context overflow resets the total to the window size.
//! So a line counts only when the total advanced by exactly `last`; that one
//! rule covers all three, and a `last` without a total is trusted as is.
//!
//! These shapes were checked line by line against the openai/codex sources
//! (`protocol.rs`: `TokenCountEvent`, `TokenUsage`, `TokenUsageInfo`,
//! `TokenUsageInfo::new_or_append` / `fill_to_context_window`; session
//! `update_rate_limits` / `recompute_token_usage`), not against a real
//! installation: Codex is not installed on the development machine, which the
//! source list states honestly. Unknown line shapes are skipped, never
//! guessed at. Rollouts older than a week are compressed in place to
//! `.jsonl.zst` by Codex itself and never appended to again, so a compressed
//! file is decoded whole exactly once and recognized by its cursor from then
//! on.

use super::{
    LocalUsageEvent, ScanCursor, ScanOutcome, file_identity, file_label, fnv1a64, matching_cursor,
    scan_jsonl_file, scan_zstd_jsonl_file,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read as _;
use std::path::{Path, PathBuf};

pub const SOURCE_ID: &str = "codex";

/// The single directory this source may ever read.
pub fn source_directory(home: &Path) -> PathBuf {
    home.join(".codex").join("sessions")
}

/// Header bytes read to discover the session identity and the first turn's
/// model. Rollout headers are a few hundred bytes; this is generous without
/// reading a large file twice.
const HEAD_BYTES: u64 = 64 * 1024;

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
    for file in collect_jsonl_files(&directory) {
        scan_file(&file, cursors, &mut outcome);
    }
    outcome
}

/// Every readable rollout under the directory: regular `.jsonl` files and
/// the `.jsonl.zst` form Codex compresses older rollouts into.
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
                if path.is_symlink() {
                    continue;
                }
                stack.push(path);
            } else if is_compressed(&path) || path.extension().is_some_and(|ext| ext == "jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn is_compressed(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".jsonl.zst")
}

fn scan_file(file: &Path, cursors: &[ScanCursor], outcome: &mut ScanOutcome) {
    let compressed = is_compressed(file);
    if compressed && matching_cursor(file, cursors).is_some() {
        // Codex never appends to a rollout it has compressed, so a file the
        // cursor already knows is fully read.
        return;
    }
    let mut parser = LineParser::new(file, cursors);
    let mut events = Vec::new();
    let mut on_line = |line: &str, _offset: u64| {
        if let Some(event) = parser.parse(line) {
            events.push(event);
        }
    };
    let cursor_index = if compressed {
        scan_zstd_jsonl_file(file, outcome, &mut on_line)
    } else {
        scan_jsonl_file(file, cursors, outcome, &mut on_line)
    };
    // The cursor is the only thing a resumed scan gets back: carry the parser
    // state it will need so the tail is read with the same knowledge a whole
    // file scan has.
    if let Some(index) = cursor_index
        && let Some(cursor) = outcome.cursors.get_mut(index)
    {
        cursor.tail_state = serde_json::to_string(&parser.tail_state()).ok();
    }
    outcome.events.extend(events);
    outcome.skipped.extend(parser.skips);
}

/// What a resumed scan needs to know about the part of the file it already
/// read: the running total to difference against, how many events were
/// emitted (event identities are `identity:index`), and the model in force.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct TailState {
    total: Option<TokenUsage>,
    emitted: u64,
    model: Option<String>,
}

/// Per-file parser state: the rollout identity from the header, the model in
/// force, the last cumulative total, and how many events this rollout has
/// produced so far.
struct LineParser {
    /// `thread id@rollout start` once the header is read, else the file
    /// identity. Content-based on purpose: moving or compressing a rollout
    /// keeps its events' identities, so a rename never re-counts a session.
    identity_key: String,
    file_label: String,
    session_id: Option<String>,
    model: Option<String>,
    previous_total: Option<TokenUsage>,
    emitted: u64,
    /// A cursor matched this file, so the scan sees only its tail.
    resumed: bool,
    /// The matching cursor carried parser state; without it the first
    /// visible total has no baseline.
    restored: bool,
    skips: Vec<String>,
}

impl LineParser {
    fn new(file: &Path, cursors: &[ScanCursor]) -> Self {
        let head = read_head_context(file);
        let cursor = matching_cursor(file, cursors);
        let state = cursor
            .and_then(|cursor| cursor.tail_state.as_deref())
            .and_then(|state| serde_json::from_str::<TailState>(state).ok());
        let identity_key = head.identity_key().unwrap_or_else(|| file_identity(file));
        Self {
            identity_key,
            file_label: file_label(file),
            model: state
                .as_ref()
                .and_then(|state| state.model.clone())
                .or(head.model),
            previous_total: state.as_ref().and_then(|state| state.total.clone()),
            emitted: state.as_ref().map_or(0, |state| state.emitted),
            resumed: cursor.is_some(),
            restored: state.is_some(),
            session_id: head.session_id,
            skips: Vec::new(),
        }
    }

    fn tail_state(&self) -> TailState {
        TailState {
            total: self.previous_total.clone(),
            emitted: self.emitted,
            model: self.model.clone(),
        }
    }

    fn parse(&mut self, line: &str) -> Option<LocalUsageEvent> {
        let value: Value = serde_json::from_str(line).ok()?;
        match value.get("type").and_then(Value::as_str)? {
            // The model can change between turns; the most recent context
            // line applies to the token counts that follow it.
            "turn_context" => {
                if let Some(next) = value
                    .get("payload")
                    .and_then(|payload| payload.get("model"))
                    .and_then(Value::as_str)
                {
                    self.model = Some(next.to_owned());
                }
                return None;
            }
            "session_meta" => {
                let payload = value.get("payload");
                if let Some(id) = payload
                    .and_then(|payload| payload.get("id"))
                    .and_then(Value::as_str)
                {
                    self.session_id = Some(id.to_owned());
                }
                if let Some(identity) = HeadContext::identity_from_payload(value.get("payload"))
                    && identity != self.identity_key
                {
                    // A new rollout inside the same file starts its own
                    // event numbering.
                    self.identity_key = identity;
                    self.emitted = 0;
                }
                return None;
            }
            "event_msg" => {}
            // `response_item`, `compacted`, `token_usage_record`, and any
            // type a newer Codex writes: not usage for this source.
            _ => return None,
        }
        let payload = value.get("payload")?.as_object()?;
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            return None;
        }
        // `info` is `null` until the first response reports usage.
        let info = payload.get("info")?.as_object()?;
        // Both counters are always present once `info` exists; a line
        // without a total cannot be checked against anything and is not
        // trusted.
        let total = info.get("total_token_usage").map(TokenUsage::from_value)?;
        let last = info.get("last_token_usage").map(TokenUsage::from_value);
        let usage = self.resolve_usage(last, total)?;
        if !usage.has_billable_tokens() {
            return None;
        }
        let occurred_at = value.get("timestamp").and_then(Value::as_str)?;
        let identity = format!("{}:{}", self.identity_key, self.emitted);
        self.emitted += 1;
        Some(LocalUsageEvent {
            source_event_id: format!("{:016x}", fnv1a64(identity.as_bytes())),
            occurred_at: occurred_at.to_owned(),
            session_id: self.session_id.clone(),
            model: self.model.clone(),
            // The rollout's cwd is the user's real path; it never persists.
            project_ref: None,
            input_tokens: usage.input,
            output_tokens: usage.output,
            cache_read_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            cost_estimate: None,
        })
    }

    /// Decides whether a `token_count` line is new usage and returns the
    /// delta if so.
    ///
    /// With a per-turn `last`: the line counts when the running total advanced
    /// by exactly `last`. On the first count a scan sees there is no earlier
    /// total to compare with; a fresh session's first response has
    /// `total == last`, while a larger total is inherited from the session
    /// this rollout resumes or forks and was counted in that other file.
    ///
    /// Without a `last` (cumulative-only streams) the total is differenced
    /// against the previous one; when a resumed scan has no baseline its
    /// first total stays unknown rather than being invented as a whole
    /// session's usage.
    fn resolve_usage(&mut self, last: Option<TokenUsage>, total: TokenUsage) -> Option<TokenUsage> {
        let before = self.previous_total.replace(total.clone());
        match last {
            Some(last) => {
                let genuine = match before {
                    Some(before) => total.difference_from(&before) == last,
                    None => total == last,
                };
                genuine.then_some(last)
            }
            None => match before {
                Some(before) => Some(total.difference_from(&before)),
                None if self.resumed && !self.restored => {
                    if !self
                        .skips
                        .iter()
                        .any(|skip| skip.contains("cumulative token_count after resume"))
                    {
                        let label = self.file_label.clone();
                        self.skips.push(format!(
                            "{label}: cumulative token_count after resume has no baseline"
                        ));
                    }
                    None
                }
                None => Some(total),
            },
        }
    }
}

/// The fields this source records from one `TokenUsage` object, all of them
/// as Codex reports them: `cached_input_tokens` are reads,
/// `cache_write_input_tokens` (v0.145+) are writes, and each stays `None` when
/// the rollout does not carry it. `reasoning_output_tokens` and
/// `total_tokens` are not separate classes here — reasoning is part of the
/// reported output and `total_tokens` a sum of the others.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct TokenUsage {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
}

impl TokenUsage {
    fn from_value(value: &Value) -> Self {
        let Some(object) = value.as_object() else {
            return Self::default();
        };
        let number = |key: &str| object.get(key).and_then(Value::as_u64);
        Self {
            input: number("input_tokens"),
            output: number("output_tokens"),
            cache_read: number("cached_input_tokens"),
            cache_write: number("cache_write_input_tokens"),
        }
    }

    fn has_billable_tokens(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_write]
            .into_iter()
            .flatten()
            .any(|value| value > 0)
    }

    /// Per-field difference from an earlier cumulative total. A field missing
    /// from either side stays unknown; a counter that moves backwards is a
    /// reset or a rewritten file, not negative usage, so it clamps to zero.
    fn difference_from(&self, earlier: &Self) -> Self {
        let subtract = |now: Option<u64>, before: Option<u64>| match (now, before) {
            (Some(now), Some(before)) => Some(now.saturating_sub(before)),
            _ => now,
        };
        Self {
            input: subtract(self.input, earlier.input),
            output: subtract(self.output, earlier.output),
            cache_read: subtract(self.cache_read, earlier.cache_read),
            cache_write: subtract(self.cache_write, earlier.cache_write),
        }
    }
}

struct HeadContext {
    session_id: Option<String>,
    rollout_started_at: Option<String>,
    model: Option<String>,
}

impl HeadContext {
    /// `thread id@rollout start`: the `session_meta` pair that stays the same
    /// wherever the file lives and differs between two rollouts of one
    /// thread (a revert writes a new file under the same id).
    fn identity_key(&self) -> Option<String> {
        Some(format!(
            "{}@{}",
            self.session_id.as_deref()?,
            self.rollout_started_at.as_deref()?
        ))
    }

    fn identity_from_payload(payload: Option<&Value>) -> Option<String> {
        let payload = payload?;
        let id = payload.get("id")?.as_str()?;
        let started = payload.get("timestamp")?.as_str()?;
        Some(format!("{id}@{started}"))
    }
}

/// Reads the first [`HEAD_BYTES`] of a rollout and extracts the session
/// identity and the most recent turn model there. The full file is never read
/// into memory just to find its header.
fn read_head_context(file: &Path) -> HeadContext {
    let mut context = HeadContext {
        session_id: None,
        rollout_started_at: None,
        model: None,
    };
    let Ok(handle) = std::fs::File::open(file) else {
        return context;
    };
    let mut head = Vec::new();
    if handle.take(HEAD_BYTES).read_to_end(&mut head).is_err() {
        return context;
    }
    let head = String::from_utf8_lossy(&head);
    for line in head.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                let payload = value.get("payload");
                if let Some(id) = payload
                    .and_then(|payload| payload.get("id"))
                    .and_then(Value::as_str)
                {
                    context.session_id = Some(id.to_owned());
                }
                if let Some(started) = payload
                    .and_then(|payload| payload.get("timestamp"))
                    .and_then(Value::as_str)
                {
                    context.rollout_started_at = Some(started.to_owned());
                }
            }
            Some("turn_context") => {
                if let Some(model) = value
                    .get("payload")
                    .and_then(|payload| payload.get("model"))
                    .and_then(Value::as_str)
                {
                    context.model = Some(model.to_owned());
                }
            }
            _ => {}
        }
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures follow the public rollout shape as openai/codex writes it
    // (protocol.rs `TokenCountEvent`/`TokenUsage`/`TokenUsageInfo`, rollout
    // recorder line envelope). Codex is not installed on the development
    // machine, so real-file verification is still pending — recorded in the
    // source-list UI. Values are synthetic.
    const META_LINE: &str = r#"{"timestamp":"2026-11-10T08:59:00.000Z","type":"session_meta","payload":{"id":"0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01","timestamp":"2026-11-10T08:59:00.000Z","cwd":"D:\\AI\\TokenOwl","originator":"codex_cli_rs","cli_version":"0.145.0","source":"cli"}}"#;
    const TURN_CONTEXT: &str = r#"{"timestamp":"2026-11-10T08:59:30.000Z","type":"turn_context","payload":{"turn_id":"turn-1","cwd":"D:\\AI\\TokenOwl","approval_policy":"never","sandbox_policy":{"type":"danger-full-access"},"model":"gpt-5.2-codex","effort":"medium"}}"#;
    const RATE_LIMITS: &str = r#""rate_limits":{"limit_id":null,"limit_name":null,"primary":{"used_percent":0.0,"window_minutes":60,"resets_at":1800000000},"secondary":{"used_percent":12.5,"window_minutes":10080,"resets_at":1800100000},"credits":null,"individual_limit":null,"spend_control_reached":null,"plan_type":null,"rate_limit_reached_type":null}"#;

    /// A `token_count` line exactly as `TokenUsageInfo` serializes: every
    /// counter of `TokenUsage` is present, zero or not.
    fn token_count(timestamp: &str, total: [u64; 4], last: [u64; 4]) -> String {
        let usage = |[input, cached, cache_write, output]: [u64; 4]| {
            format!(
                r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"cache_write_input_tokens":{cache_write},"output_tokens":{output},"reasoning_output_tokens":0,"total_tokens":{}}}"#,
                input + output
            )
        };
        format!(
            r#"{{"timestamp":"{timestamp}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{},"last_token_usage":{},"model_context_window":272000}},{RATE_LIMITS}}}}}"#,
            usage(total),
            usage(last)
        )
    }

    const FIRST_TURN: &str = r#"{"timestamp":"2026-11-10T09:00:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"cache_write_input_tokens":25,"output_tokens":450,"reasoning_output_tokens":0,"total_tokens":1975},"last_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"cache_write_input_tokens":25,"output_tokens":450,"reasoning_output_tokens":0,"total_tokens":1975},"model_context_window":272000},"rate_limits":{"limit_id":null,"limit_name":null,"primary":{"used_percent":0.0,"window_minutes":60,"resets_at":1800000000},"secondary":{"used_percent":12.5,"window_minutes":10080,"resets_at":1800100000},"credits":null,"individual_limit":null,"spend_control_reached":null,"plan_type":null,"rate_limit_reached_type":null}}}"#;
    /// The same info re-emitted by a rate-limit update: not new usage.
    const FIRST_TURN_REEMITTED: &str = r#"{"timestamp":"2026-11-10T09:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"cache_write_input_tokens":25,"output_tokens":450,"reasoning_output_tokens":0,"total_tokens":1975},"last_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"cache_write_input_tokens":25,"output_tokens":450,"reasoning_output_tokens":0,"total_tokens":1975},"last_usage_includes_reasoning":false,"model_context_window":272000},"rate_limits":{"limit_id":"codex","limit_name":"secondary","primary":{"used_percent":3.0,"window_minutes":60,"resets_at":1800000000},"secondary":{"used_percent":12.6,"window_minutes":10080,"resets_at":1800100000},"credits":null,"individual_limit":null,"spend_control_reached":null,"plan_type":"plus","rate_limit_reached_type":null}}}"#;
    const SECOND_TURN: &str = r#"{"timestamp":"2026-11-10T09:01:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1300,"cached_input_tokens":320,"cache_write_input_tokens":25,"output_tokens":500,"reasoning_output_tokens":0,"total_tokens":2145},"last_token_usage":{"input_tokens":100,"cached_input_tokens":20,"cache_write_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":0,"total_tokens":170},"last_usage_includes_reasoning":false,"model_context_window":272000},"rate_limits":null}}"#;
    /// A context-size estimate: `last` carries only `total_tokens`, the total
    /// is unchanged.
    const CONTEXT_ESTIMATE: &str = r#"{"timestamp":"2026-11-10T09:01:30.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1300,"cached_input_tokens":320,"cache_write_input_tokens":25,"output_tokens":500,"reasoning_output_tokens":0,"total_tokens":2145},"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":43110},"last_usage_includes_reasoning":true,"model_context_window":272000},"rate_limits":null}}"#;
    /// An unrecoverable context overflow: the total is reset to the window
    /// size and every other counter to zero.
    const CONTEXT_RESET: &str = r#"{"timestamp":"2026-11-10T09:02:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":0,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":272000},"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":269855},"model_context_window":272000},"rate_limits":null}}"#;
    /// The provider delta after that reset: the total grows by exactly `last`.
    const TURN_AFTER_RESET: &str = r#"{"timestamp":"2026-11-10T09:03:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":800,"cached_input_tokens":600,"cache_write_input_tokens":0,"output_tokens":120,"reasoning_output_tokens":0,"total_tokens":272920},"last_token_usage":{"input_tokens":800,"cached_input_tokens":600,"cache_write_input_tokens":0,"output_tokens":120,"reasoning_output_tokens":0,"total_tokens":920},"model_context_window":272000},"rate_limits":null}}"#;
    const NULL_INFO: &str = r#"{"timestamp":"2025-01-03T12:00:00.000Z","ordinal":7,"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":null,"limit_name":null,"primary":{"used_percent":0.0,"window_minutes":60,"resets_at":1800000000},"secondary":{"used_percent":12.5,"window_minutes":10080,"resets_at":1800100000},"credits":null,"individual_limit":null,"spend_control_reached":null,"plan_type":null,"rate_limit_reached_type":null}}}"#;
    /// A rollout that resumes another one: its first count inherits the
    /// earlier total, so `total != last`; the next response grows that
    /// total by exactly its own delta.
    const INHERITED_FIRST_COUNT: &str = r#"{"timestamp":"2026-11-10T10:00:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5000,"cached_input_tokens":1000,"cache_write_input_tokens":25,"output_tokens":900,"reasoning_output_tokens":0,"total_tokens":6925},"last_token_usage":{"input_tokens":100,"cached_input_tokens":20,"cache_write_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":0,"total_tokens":170},"model_context_window":272000},"rate_limits":null}}"#;
    const INHERITED_SECOND_COUNT: &str = r#"{"timestamp":"2026-11-10T10:01:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5100,"cached_input_tokens":1020,"cache_write_input_tokens":25,"output_tokens":950,"reasoning_output_tokens":0,"total_tokens":7095},"last_token_usage":{"input_tokens":100,"cached_input_tokens":20,"cache_write_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":0,"total_tokens":170},"model_context_window":272000},"rate_limits":null}}"#;
    const CUMULATIVE_1: &str = r#"{"timestamp":"2026-11-10T09:02:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2000,"cached_input_tokens":400,"output_tokens":700,"reasoning_output_tokens":0,"total_tokens":3100}}}}"#;
    const CUMULATIVE_2: &str = r#"{"timestamp":"2026-11-10T09:03:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2300,"cached_input_tokens":450,"output_tokens":760,"reasoning_output_tokens":0,"total_tokens":3510}}}}"#;
    /// Lines a current Codex writes that carry no usage for this source.
    const OTHER_LINES: &str = concat!(
        r#"{"timestamp":"2026-11-10T09:00:01.000Z","type":"event_msg","payload":{"type":"agent_reasoning","text":"…"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-10T09:00:02.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"…"}]}}"#,
        "\n",
        r#"{"timestamp":"2026-11-10T09:00:03.000Z","type":"compacted","payload":{"message":"…"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-10T09:00:04.000Z","type":"token_usage_record","payload":{"thread_id":"0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01","turn_id":"turn-1","response_id":"resp_1","usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":1,"reasoning_output_tokens":0,"total_tokens":2}}}"#,
        "\n",
        r#"{"timestamp":"2026-11-10T09:00:05.000Z","type":"some_future_type","payload":{"anything":true}}"#,
        "\nnot json\n"
    );

    fn home(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "tokenowl-codex-{name}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(4)
        ))
    }

    fn write_rollout(home: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let day = source_directory(home).join("2026").join("11").join("10");
        std::fs::create_dir_all(&day).expect("day dir");
        let file = day.join(name);
        std::fs::write(&file, body).expect("write");
        file
    }

    fn write_session(home: &Path, body: &str) -> std::path::PathBuf {
        write_rollout(
            home,
            "rollout-2026-11-10T08-59-00-0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01.jsonl",
            body,
        )
    }

    #[test]
    fn per_turn_deltas_are_summed_not_cumulative_totals() {
        let home = home("deltas");
        write_session(
            &home,
            &format!("{META_LINE}\n{TURN_CONTEXT}\n{OTHER_LINES}{FIRST_TURN}\n{SECOND_TURN}\n"),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(
            outcome.events[0].session_id.as_deref(),
            Some("0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01")
        );
        assert_eq!(outcome.events[0].model.as_deref(), Some("gpt-5.2-codex"));
        assert_eq!(outcome.events[0].input_tokens, Some(1_200));
        assert_eq!(outcome.events[0].output_tokens, Some(450));
        assert_eq!(outcome.events[0].cache_read_tokens, Some(300));
        assert_eq!(outcome.events[0].cache_write_tokens, Some(25));
        assert!(
            outcome.events[0].project_ref.is_none(),
            "the cwd never persists"
        );
        // The second event is 100/50, not the 1300/500 cumulative total: a
        // naive total-based parser over-counts every multi-turn session.
        assert_eq!(outcome.events[1].input_tokens, Some(100));
        assert_eq!(outcome.events[1].output_tokens, Some(50));
        assert_eq!(outcome.events[1].cache_write_tokens, Some(0));
        assert_eq!(outcome.skipped, Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn cumulative_only_streams_are_differenced() {
        let home = home("cumulative");
        write_session(
            &home,
            &format!("{META_LINE}\n{CUMULATIVE_1}\n{CUMULATIVE_2}\n"),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(outcome.events[0].input_tokens, Some(2_000));
        assert_eq!(outcome.events[1].input_tokens, Some(300));
        assert_eq!(outcome.events[1].output_tokens, Some(60));
        assert_eq!(outcome.events[1].cache_write_tokens, None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A cumulative total that moves backwards is a reset or a rewritten
    /// counter, never negative usage: the difference clamps to zero, the
    /// line carries no event, and the total after the reset is its own delta.
    #[test]
    fn a_cumulative_counter_that_moves_backwards_is_not_negative_usage() {
        let home = home("backwards");
        // CUMULATIVE_2 is 2300; the line after it drops to 1500.
        let lower = CUMULATIVE_2.replace("2300", "1500");
        write_session(
            &home,
            &format!("{META_LINE}\n{CUMULATIVE_2}\n{lower}\n{CUMULATIVE_2}\n"),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(
            outcome.events.len(),
            2,
            "the first total and the recovery after the reset"
        );
        assert_eq!(outcome.events[0].input_tokens, Some(2_300));
        assert_eq!(outcome.events[1].input_tokens, Some(800));
        assert!(
            outcome
                .events
                .iter()
                .all(|event| event.input_tokens.is_some_and(|tokens| tokens > 0)),
            "no event carries a negative or zero delta"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn lines_without_usage_are_skipped() {
        let home = home("skip");
        write_session(&home, &format!("{META_LINE}\n{OTHER_LINES}{NULL_INFO}\n"));
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events, Vec::new());
        assert_eq!(outcome.skipped, Vec::<String>::new());
        assert_eq!(outcome.errors, Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A rate-limit update re-emits the current `info` unchanged, so the
    /// same `last_token_usage` appears twice in a row. Only the line where
    /// the total advanced by `last` is usage.
    #[test]
    fn a_rate_limit_re_emission_is_not_counted_twice() {
        let home = home("reemit");
        write_session(
            &home,
            &format!(
                "{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n{FIRST_TURN_REEMITTED}\n{FIRST_TURN_REEMITTED}\n{SECOND_TURN}\n"
            ),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2, "one event per real response");
        assert_eq!(outcome.events[0].input_tokens, Some(1_200));
        assert_eq!(outcome.events[1].input_tokens, Some(100));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The resumed tail has no earlier lines to difference against; the
    /// cursor carries the last total so a re-emission right after the
    /// resume point is still recognized.
    #[test]
    fn a_resumed_scan_keeps_its_baseline_so_re_emissions_stay_uncounted() {
        let home = home("resume-baseline");
        let file = write_session(
            &home,
            &format!("{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n"),
        );
        let first = scan(&home, &[]);
        assert_eq!(first.events.len(), 1);
        let state = first.cursors[0]
            .tail_state
            .as_deref()
            .expect("the cursor carries parser state");
        assert!(
            state.contains("\"emitted\":1"),
            "the emitted counter is part of the state: {state}"
        );

        let mut body = std::fs::read_to_string(&file).expect("read");
        body.push_str(FIRST_TURN_REEMITTED);
        body.push('\n');
        body.push_str(SECOND_TURN);
        body.push('\n');
        std::fs::write(&file, body).expect("append");
        let second = scan(&home, &first.cursors);
        assert_eq!(
            second.events.len(),
            1,
            "only the real response after the resume point counts"
        );
        assert_eq!(second.events[0].input_tokens, Some(100));
        assert_ne!(
            second.events[0].source_event_id, first.events[0].source_event_id,
            "the identity is the rollout plus its event index, not a byte offset"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A rollout that resumes or forks a session starts with the earlier
    /// total already in place; that usage belongs to the other file.
    #[test]
    fn inherited_totals_are_not_this_rollouts_usage() {
        let home = home("inherited");
        write_session(
            &home,
            &format!("{META_LINE}\n{INHERITED_FIRST_COUNT}\n{INHERITED_SECOND_COUNT}\n"),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(
            outcome.events.len(),
            1,
            "the first count carries inherited usage and is a baseline only"
        );
        assert_eq!(outcome.events[0].input_tokens, Some(100));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Neither a local context estimate (a `last` of only `total_tokens`)
    /// nor the context-overflow reset invents usage, and the real response
    /// after a reset is still counted with the difference rule.
    #[test]
    fn context_estimates_and_resets_do_not_invent_usage() {
        let home = home("reset");
        write_session(
            &home,
            &format!(
                "{META_LINE}\n{FIRST_TURN}\n{SECOND_TURN}\n{CONTEXT_ESTIMATE}\n{CONTEXT_RESET}\n{TURN_AFTER_RESET}\n"
            ),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(
            outcome.events.len(),
            3,
            "first, second, and after-reset responses"
        );
        assert_eq!(outcome.events[2].input_tokens, Some(800));
        assert_eq!(outcome.events[2].cache_read_tokens, Some(600));
        assert_eq!(outcome.events[2].output_tokens, Some(120));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// v0.36–v0.44 era rollouts: five `TokenUsage` counters (no cache
    /// writes), `turn_context` not yet written, no `ordinal`.
    #[test]
    fn older_rollouts_without_cache_writes_or_turn_context_parse() {
        let home = home("older");
        let older_count = |timestamp: &str, total: [u64; 3], last: [u64; 3]| {
            let usage = |[input, cached, output]: [u64; 3]| {
                format!(
                    r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output},"reasoning_output_tokens":0,"total_tokens":{}}}"#,
                    input + output
                )
            };
            format!(
                r#"{{"timestamp":"{timestamp}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{},"last_token_usage":{},"model_context_window":272000}}}}}}"#,
                usage(total),
                usage(last)
            )
        };
        let older_meta = r#"{"timestamp":"2025-06-01T08:59:00.000Z","type":"session_meta","payload":{"id":"0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01","timestamp":"2025-06-01T08:59:00.000Z","cwd":"D:\\AI\\TokenOwl","originator":"codex_cli_rs","cli_version":"0.36.0","source":"cli"}}"#;
        write_session(
            &home,
            &format!(
                "{older_meta}\n{}\n{}\n",
                older_count(
                    "2025-06-01T09:00:00.000Z",
                    [1200, 300, 450],
                    [1200, 300, 450]
                ),
                older_count("2025-06-01T09:01:00.000Z", [1300, 320, 500], [100, 20, 50]),
            ),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(
            outcome.events[0].model, None,
            "no turn_context names a model"
        );
        assert_eq!(outcome.events[0].cache_write_tokens, None);
        assert_eq!(outcome.events[0].cache_read_tokens, Some(300));
        assert_eq!(outcome.events[1].input_tokens, Some(100));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Paginated history mode stamps every line with an `ordinal`; the
    /// lines are otherwise the same and must parse the same.
    #[test]
    fn paginated_rollouts_with_ordinals_parse() {
        let home = home("paginated");
        let with_ordinal = |line: &str, ordinal: u64| {
            line.replacen("\"type\":", &format!("\"ordinal\":{ordinal},\"type\":"), 1)
        };
        write_session(
            &home,
            &format!(
                "{}\n{}\n{}\n{}\n",
                with_ordinal(META_LINE, 0),
                with_ordinal(TURN_CONTEXT, 3),
                with_ordinal(
                    &token_count(
                        "2026-11-10T09:00:00.000Z",
                        [1200, 300, 25, 450],
                        [1200, 300, 25, 450],
                    ),
                    7
                ),
                with_ordinal(
                    &token_count(
                        "2026-11-10T09:01:00.000Z",
                        [1300, 320, 25, 500],
                        [100, 20, 0, 50],
                    ),
                    9
                ),
            ),
        );
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(outcome.events[1].input_tokens, Some(100));
        assert_eq!(outcome.events[1].cache_write_tokens, Some(0));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A compressed rollout as a reference encoder writes it (zstd level 3,
    /// the level Codex uses) and its plain twin, generated together.
    const COMPRESSED_FIXTURE: &[u8] =
        include_bytes!("../../tests/fixtures/codex/rollout-compressed.jsonl.zst");
    const PLAIN_FIXTURE: &str = include_str!("../../tests/fixtures/codex/rollout-compressed.jsonl");

    /// Codex compresses rollouts older than a week in place. The compressed
    /// file yields exactly what its plain twin does — same events, same
    /// identities — because the identity comes from the rollout's content.
    #[test]
    fn a_compressed_rollout_reads_like_its_plain_twin() {
        let plain_home = home("zst-plain");
        write_session(&plain_home, PLAIN_FIXTURE);
        let plain = scan(&plain_home, &[]);
        assert_eq!(plain.events.len(), 2, "the twin itself has two responses");
        let _ = std::fs::remove_dir_all(&plain_home);

        let home = home("zst");
        let day = source_directory(&home).join("2026").join("11").join("10");
        std::fs::create_dir_all(&day).expect("day dir");
        let compressed =
            day.join("rollout-2026-11-10T08-59-00-0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01.jsonl.zst");
        std::fs::write(&compressed, COMPRESSED_FIXTURE).expect("write zst");
        let outcome = scan(&home, &[]);
        assert_eq!(outcome.events, plain.events);
        assert_eq!(outcome.events[0].input_tokens, Some(1_200));
        assert_eq!(outcome.events[1].input_tokens, Some(100));
        assert_eq!(outcome.scanned_files, 1);
        assert_eq!(outcome.skipped, Vec::<String>::new());
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(
            outcome.cursors[0].offset,
            u64::try_from(COMPRESSED_FIXTURE.len()).unwrap(),
            "the cursor describes the compressed bytes"
        );

        // Codex never appends to a compressed rollout: the next scan
        // recognizes it and does not decode it again.
        let again = scan(&home, &outcome.cursors);
        assert_eq!(again.events, Vec::new());
        assert_eq!(again.scanned_files, 0);
        assert_eq!(again.errors, Vec::<String>::new());

        // A file replaced under the same name no longer matches the cursor
        // and is read again; one that is not a zstd stream is reported.
        write_rollout(
            &home,
            "rollout-2026-11-10T08-59-00-0196c0a2-7f3d-7c2e-9a51-3f6d2b8e4c01.jsonl.zst",
            "{\"type\":\"session_meta\"}\n",
        );
        let replaced = scan(&home, &outcome.cursors);
        assert_eq!(replaced.events, Vec::new());
        assert_eq!(replaced.errors.len(), 1);
        assert!(replaced.errors[0].contains("not a zstd stream"));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Moving a rollout (Codex compresses in place; users archive) must not
    /// turn its events into new ones: identities come from the rollout's
    /// own identity, so the store's unique key still recognizes them.
    #[test]
    fn moving_a_rollout_keeps_its_event_identities() {
        let home = home("moved");
        let file = write_session(
            &home,
            &format!("{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n{SECOND_TURN}\n"),
        );
        let before = scan(&home, &[]);
        let moved = file.with_file_name("rollout-2026-11-10T08-59-00-moved.jsonl");
        std::fs::rename(&file, &moved).expect("move");
        let after = scan(&home, &before.cursors);
        assert_eq!(
            after.events.len(),
            2,
            "the moved file has no cursor and is read whole"
        );
        assert_eq!(
            after.events, before.events,
            "every event keeps its identity across the move"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_complete_scan_resumes_without_re_emitting_or_double_counting() {
        let home = home("resume");
        let file = write_session(
            &home,
            &format!("{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n"),
        );
        let first = scan(&home, &[]);
        assert_eq!(first.events.len(), 1);
        let second = scan(&home, &first.cursors);
        assert!(second.events.is_empty(), "nothing new was appended");

        // Append one more turn. The resumed scan sees only the new bytes and
        // uses the per-turn delta from that record.
        let mut body = std::fs::read_to_string(&file).expect("read");
        body.push_str(SECOND_TURN);
        body.push('\n');
        std::fs::write(&file, body).expect("append");
        let third = scan(&home, &second.cursors);
        assert_eq!(third.events.len(), 1);
        assert_eq!(third.events[0].input_tokens, Some(100));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A truncated file restarts from the beginning and re-reads what is
    /// left; a replaced file restarts too. Both keep the rollout's
    /// identity, so the store's unique key sees the same events instead of
    /// new ones.
    #[test]
    fn a_rewritten_or_truncated_session_file_restarts_from_the_beginning() {
        let home = home("rewrite");
        let file = write_session(
            &home,
            &format!("{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n{SECOND_TURN}\n"),
        );
        let first = scan(&home, &[]);
        assert_eq!(first.events.len(), 2);

        // Truncated behind the cursor: the anchor no longer matches.
        std::fs::write(
            &file,
            format!("{META_LINE}\n{TURN_CONTEXT}\n{FIRST_TURN}\n"),
        )
        .expect("truncate");
        let truncated = scan(&home, &first.cursors);
        assert_eq!(truncated.events.len(), 1, "re-read from the start");
        assert_eq!(truncated.events[0], first.events[0]);

        // Replaced with a different single response: the same rollout
        // identity at index 0, so the store keeps the row it already holds
        // rather than counting the session twice.
        std::fs::write(
            &file,
            format!(
                "{META_LINE}\n{TURN_CONTEXT}\n{}\n",
                token_count("2026-11-10T09:05:00.000Z", [900, 0, 0, 90], [900, 0, 0, 90])
            ),
        )
        .expect("replace");
        let replaced = scan(&home, &truncated.cursors);
        assert_eq!(replaced.events.len(), 1);
        assert_eq!(replaced.events[0].input_tokens, Some(900));
        assert_eq!(
            replaced.events[0].source_event_id,
            first.events[0].source_event_id
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A half-written trailing line must not be parsed or skipped past: the
    /// cursor stays before it, so completing the line later picks it up.
    #[test]
    fn a_partial_trailing_line_waits_for_its_newline() {
        let home = home("partial");
        let file = write_session(&home, &format!("{META_LINE}\n"));
        let first = scan(&home, &[]);
        assert_eq!(first.events, Vec::new());

        let mut body = std::fs::read_to_string(&file).expect("read");
        let split = FIRST_TURN.len() / 2;
        body.push_str(&FIRST_TURN[..split]);
        std::fs::write(&file, &body).expect("write partial");
        let second = scan(&home, &first.cursors);
        assert!(second.events.is_empty(), "a truncated record is not usage");
        assert_eq!(second.cursors, first.cursors, "the cursor stops before it");

        body.push_str(&FIRST_TURN[split..]);
        body.push('\n');
        std::fs::write(&file, body).expect("complete");
        let third = scan(&home, &second.cursors);
        assert_eq!(third.events.len(), 1);
        assert_eq!(third.events[0].input_tokens, Some(1_200));
        let _ = std::fs::remove_dir_all(&home);
    }
}
