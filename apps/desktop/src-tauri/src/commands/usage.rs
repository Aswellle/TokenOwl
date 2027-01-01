//! Local coding-agent usage commands. A separate data domain from the
//! remote quota pipeline: opt-in, read-only scans of known directories,
//! idempotent persistence, no upload path.

use super::{AppHandle, AppRuntime, Arc, CommandError, Emitter as _, State, unix_seconds};
use crate::usage::{ScanCursor, ScanOutcome, claude_code, codex, opencode};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Settings key carrying the per-source opt-in map. Absent or malformed
/// means everything is off — the safe default for a privacy-sensitive
/// source.
pub(super) const LOCAL_SOURCES_KEY: &str = "local_usage_sources";

/// The known sources with their human-facing descriptions. The directories
/// column is what the user is shown before opting in — the whole privacy
/// contract in one row.
pub fn known_sources() -> Vec<KnownSource> {
    vec![
        KnownSource {
            id: claude_code::SOURCE_ID.to_owned(),
            name: "Claude Code".to_owned(),
            directories: vec!["~/.claude/projects".to_owned()],
            file_types: vec!["*.jsonl".to_owned()],
            collected: vec![
                "时间戳".to_owned(),
                "会话 ID".to_owned(),
                "模型名".to_owned(),
                "项目标识（工具自身的编码目录名）".to_owned(),
                "四类 Token 计数".to_owned(),
            ],
            never_collected: vec![
                "提示词正文".to_owned(),
                "回复正文".to_owned(),
                "源码片段".to_owned(),
            ],
            verified: true,
        },
        KnownSource {
            id: codex::SOURCE_ID.to_owned(),
            name: "Codex CLI".to_owned(),
            directories: vec!["~/.codex/sessions".to_owned()],
            file_types: vec!["*.jsonl".to_owned(), "*.jsonl.zst".to_owned()],
            collected: vec![
                "时间戳".to_owned(),
                "会话 ID".to_owned(),
                "模型名".to_owned(),
                "Token 计数（输入、输出、缓存读；缓存写仅在记录中存在时）".to_owned(),
            ],
            never_collected: vec![
                "提示词正文".to_owned(),
                "回复正文".to_owned(),
                "工作目录路径".to_owned(),
            ],
            // The parser was checked line by line against the public
            // rollout format as openai/codex writes it, but Codex is not
            // installed on the development machine: no real file has been
            // read yet, so this stays honestly unverified.
            verified: false,
        },
        KnownSource {
            id: opencode::SOURCE_ID.to_owned(),
            name: "OpenCode".to_owned(),
            directories: vec!["~/.local/share/opencode（或 $XDG_DATA_HOME/opencode）".to_owned()],
            file_types: vec!["opencode.db、opencode-<渠道>.db".to_owned()],
            collected: vec![
                "时间戳".to_owned(),
                "会话 ID".to_owned(),
                "模型名".to_owned(),
                "四类 Token 计数".to_owned(),
            ],
            never_collected: vec![
                "提示词正文".to_owned(),
                "回复正文".to_owned(),
                "消息内容与错误信息".to_owned(),
                "工作目录路径".to_owned(),
            ],
            // Checked against the v2.7.0 sources. OpenCode keeps no session
            // database on the development machine, so no real file has been
            // read and this stays honestly unverified.
            verified: false,
        },
    ]
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownSource {
    pub id: String,
    pub name: String,
    pub directories: Vec<String>,
    pub file_types: Vec<String>,
    pub collected: Vec<String>,
    pub never_collected: Vec<String>,
    /// Whether the parser has been verified against real on-disk data.
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSourcesView {
    pub sources: Vec<KnownSource>,
    /// Per-source enabled state; an unknown id reads as disabled.
    pub enabled: Vec<String>,
}

pub fn enabled_local_usage_sources(runtime: &AppRuntime) -> Result<Vec<String>, CommandError> {
    let repository = runtime.repository()?;
    Ok(match repository.get_setting(LOCAL_SOURCES_KEY)? {
        Some(serde_json::Value::Array(values)) => values
            .into_iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    })
}

/// Settings key holding per-source scan cursors. A cursor contains a hashed
/// file identity, an offset, and a size+mtime signature — never a path.
pub(super) const LOCAL_CURSORS_KEY: &str = "local_usage_cursors";

/// Reads the persisted cursor set; malformed storage means "scan from the
/// start", which is safe because event insertion is idempotent.
pub(super) fn load_cursors(
    repository: &crate::storage::LocalRepository,
) -> Result<BTreeMap<String, Vec<ScanCursor>>, CommandError> {
    match repository.get_setting(LOCAL_CURSORS_KEY)? {
        Some(value) => Ok(serde_json::from_value(value).unwrap_or_default()),
        None => Ok(BTreeMap::new()),
    }
}

/// Stores one source's cursors, replacing the previous set. The settings
/// table is JSON, so this needs no migration.
pub(super) fn save_cursors(
    repository: &crate::storage::LocalRepository,
    source_id: &str,
    cursors: &[ScanCursor],
) -> Result<(), CommandError> {
    let mut all = load_cursors(repository)?;
    all.insert(source_id.to_owned(), cursors.to_vec());
    let value = serde_json::to_value(&all)
        .map_err(|error| CommandError::InvalidInput(error.to_string()))?;
    repository.set_setting(LOCAL_CURSORS_KEY, &value)?;
    Ok(())
}

/// Drops cursors for one source, or all cursors when `source_id` is `None`.
/// Called whenever stored events are deleted so a later scan re-reads the
/// files that produced them.
pub(super) fn clear_cursors(
    repository: &crate::storage::LocalRepository,
    source_id: Option<&str>,
) -> Result<(), CommandError> {
    match source_id {
        Some(id) => {
            let mut all = load_cursors(repository)?;
            if all.remove(id).is_some() {
                let value = serde_json::to_value(&all)
                    .map_err(|error| CommandError::InvalidInput(error.to_string()))?;
                repository.set_setting(LOCAL_CURSORS_KEY, &value)?;
            }
        }
        None => {
            repository.set_setting(LOCAL_CURSORS_KEY, &serde_json::Value::Array(Vec::new()))?;
        }
    }
    Ok(())
}

#[tauri::command]
pub fn local_usage_sources_get(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<LocalSourcesView, CommandError> {
    Ok(LocalSourcesView {
        sources: known_sources(),
        enabled: enabled_local_usage_sources(&state)?,
    })
}

/// Enables or disables one source. Disabling also deletes that source's
/// stored events — "off" means the data is gone, not hidden. Enabling starts
/// a scan right away instead of making the user wait for the next background
/// tick, or press "scan" to see anything at all.
#[tauri::command]
pub fn local_usage_source_set(
    source_id: String,
    enabled: bool,
    state: State<'_, Arc<AppRuntime>>,
    app: AppHandle,
) -> Result<(), CommandError> {
    if !known_sources().iter().any(|source| source.id == source_id) {
        return Err(CommandError::InvalidInput(format!(
            "unknown local usage source `{source_id}`"
        )));
    }
    let repository = state.repository()?;
    let mut enabled_ids: Vec<String> = enabled_local_usage_sources(&state)?
        .into_iter()
        .filter(|id| *id != source_id)
        .collect();
    if enabled {
        enabled_ids.push(source_id.clone());
    } else {
        repository.clear_local_usage_events(Some(&source_id))?;
        // Re-enabling must re-read the files: the deleted events cannot be
        // reconstructed from a cursor that already points past them.
        clear_cursors(&repository, Some(&source_id))?;
    }
    let value = serde_json::to_value(&enabled_ids)
        .map_err(|error| CommandError::InvalidInput(error.to_string()))?;
    repository.set_setting(LOCAL_SOURCES_KEY, &value)?;
    if enabled {
        spawn_scan_and_notify(
            Arc::clone(state.inner()),
            app,
            Some(source_id),
            "source enabled",
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalScanView {
    pub source_id: String,
    pub scanned_files: usize,
    pub new_events: usize,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

/// Settings key for the background scan cadence, in whole seconds. Absent or
/// malformed means the default; the value is clamped to
/// [`MIN_LOCAL_SCAN_INTERVAL`]..=[`MAX_LOCAL_SCAN_INTERVAL`] so a stray edit
/// cannot turn the loop into a busy poll or a once-an-hour refresh.
pub(super) const LOCAL_SCAN_INTERVAL_KEY: &str = "local_usage_scan_interval_secs";
/// Default cadence of the background scan. Low on purpose: the sources gain
/// at most one record per agent turn, and an incremental scan only stats the
/// files it already read, so a tighter loop would re-read the same bytes.
const DEFAULT_LOCAL_SCAN_INTERVAL: Duration = Duration::from_secs(20);
/// The band a user may configure. The floor keeps the loop a light refresh,
/// never a poll; the ceiling keeps a visible session's numbers current.
const MIN_LOCAL_SCAN_INTERVAL: Duration = Duration::from_secs(10);
const MAX_LOCAL_SCAN_INTERVAL: Duration = Duration::from_secs(30);
/// Wake-up when no source is enabled: the loop then only re-reads the opt-in
/// setting, touching no agent file.
pub(super) const LOCAL_SCAN_IDLE_INTERVAL: Duration = Duration::from_secs(60);

/// Webview event sent after a scan stored new events; the payload is the
/// number of events stored. The panel refreshes its summary on it instead of
/// driving scans itself, so data stays current while the window is hidden.
pub const LOCAL_USAGE_UPDATED_EVENT: &str = "local-usage:updated";

/// One local-usage scan at a time across every entrance — the background
/// loop, the scan button, and enabling a source. Two overlapping scans of one
/// source would read the same bytes; insertion is idempotent, but the slower
/// scan could then persist an older cursor and make the next scan re-read a
/// file for nothing. Callers wait for the holder instead of racing it.
static LOCAL_SCAN_GATE: tauri::async_runtime::Mutex<()> =
    tauri::async_runtime::Mutex::const_new(());

/// The configured cadence, clamped to the allowed band; a missing or
/// malformed value is the default, never an error.
pub(super) fn scan_interval(runtime: &AppRuntime) -> Duration {
    let seconds = runtime
        .repository()
        .ok()
        .and_then(|repository| {
            repository
                .get_setting(LOCAL_SCAN_INTERVAL_KEY)
                .ok()
                .flatten()
        })
        .and_then(|value| value.as_u64());
    seconds.map_or(DEFAULT_LOCAL_SCAN_INTERVAL, |seconds| {
        Duration::from_secs(seconds).clamp(MIN_LOCAL_SCAN_INTERVAL, MAX_LOCAL_SCAN_INTERVAL)
    })
}

/// How long the background loop sleeps before its next tick: the configured
/// cadence while any source is enabled, the slower idle pace otherwise.
pub fn next_scan_delay(runtime: &AppRuntime, enabled_sources: usize) -> Duration {
    if enabled_sources == 0 {
        LOCAL_SCAN_IDLE_INTERVAL
    } else {
        scan_interval(runtime)
    }
}

/// Runs one scan and tells the webview when it stored new events. Fire and
/// forget: the caller that wants the result awaits [`scan_sources`] instead.
pub(super) fn spawn_scan_and_notify(
    runtime: Arc<AppRuntime>,
    app: AppHandle,
    source_id: Option<String>,
    trigger: &'static str,
) {
    tauri::async_runtime::spawn(async move {
        let stored = match scan_sources(Arc::clone(&runtime), source_id).await {
            Ok(views) => views.iter().map(|view| view.new_events).sum::<usize>(),
            Err(error) => {
                tracing::warn!(trigger, "local usage scan failed: {error}");
                return;
            }
        };
        if stored > 0 {
            let _ = app.emit(LOCAL_USAGE_UPDATED_EVENT, stored);
        }
    });
}

/// Scans every enabled source (or the one named) and stores only new
/// events. Disabled sources are never touched, whatever the caller asks.
///
/// The file and database work runs off the main thread: a first full scan
/// reads every session file, and as a synchronous command that froze the UI
/// thread for as long as the scan took.
pub async fn scan_sources(
    runtime: Arc<AppRuntime>,
    source_id: Option<String>,
) -> Result<Vec<LocalScanView>, CommandError> {
    scan_sources_in(runtime, source_id, dirs_home()).await
}

/// [`scan_sources`] with the home directory given explicitly. Tests go
/// through here so they never resolve the machine's real agent directories.
pub(super) async fn scan_sources_in(
    runtime: Arc<AppRuntime>,
    source_id: Option<String>,
    home: PathBuf,
) -> Result<Vec<LocalScanView>, CommandError> {
    let _turn = LOCAL_SCAN_GATE.lock().await;
    tauri::async_runtime::spawn_blocking(move || {
        scan_sources_blocking(&runtime, source_id.as_deref(), &home)
    })
    .await
    .map_err(|error| CommandError::InvalidInput(format!("local usage scan did not run: {error}")))?
}

/// [`scan_sources`] without the thread hop, with the home directory given
/// explicitly so tests never depend on the machine's own agent directories.
pub(super) fn scan_sources_blocking(
    runtime: &AppRuntime,
    source_id: Option<&str>,
    home: &Path,
) -> Result<Vec<LocalScanView>, CommandError> {
    let enabled: Vec<String> = match source_id {
        Some(id) => {
            let enabled = enabled_local_usage_sources(runtime)?;
            if !enabled.contains(&id.to_owned()) {
                return Err(CommandError::InvalidInput(format!(
                    "local usage source `{id}` is not enabled"
                )));
            }
            vec![id.to_owned()]
        }
        None => enabled_local_usage_sources(runtime)?,
    };
    let repository = runtime.repository()?;
    let cursors = load_cursors(&repository)?;
    let mut views = Vec::with_capacity(enabled.len());
    for id in enabled {
        let outcome = scan_source(&id, home, cursors.get(&id).map_or(&[][..], Vec::as_slice));
        let new_events =
            repository.insert_local_usage_events(&id, &outcome.events, unix_seconds())?;
        // Persist the cursor only after the events it produced are durable;
        // a failed insert leaves the old cursor so the next scan retries the
        // same bytes instead of skipping them forever.
        save_cursors(&repository, &id, &outcome.cursors)?;
        views.push(LocalScanView {
            source_id: id,
            scanned_files: outcome.scanned_files,
            new_events,
            skipped: outcome.skipped,
            errors: outcome.errors,
        });
    }
    Ok(views)
}

/// Manual scan from the panel's button.
#[tauri::command]
pub async fn local_usage_scan(
    state: State<'_, Arc<AppRuntime>>,
    source_id: Option<String>,
) -> Result<Vec<LocalScanView>, CommandError> {
    scan_sources(Arc::clone(state.inner()), source_id).await
}

/// Dispatch to the one parser a source id names. Unknown ids cannot happen
/// through the command path (validated above); this is still exhaustive
/// rather than stringly-typed.
fn scan_source(source_id: &str, home: &Path, cursors: &[ScanCursor]) -> ScanOutcome {
    match source_id {
        claude_code::SOURCE_ID => claude_code::scan(home, cursors),
        codex::SOURCE_ID => codex::scan(home, cursors),
        opencode::SOURCE_ID => opencode::scan(home, cursors),
        other => ScanOutcome {
            source_id: other.to_owned(),
            scanned_files: 0,
            events: Vec::new(),
            cursors: Vec::new(),
            skipped: Vec::new(),
            errors: vec!["unknown source".to_owned()],
        },
    }
}

/// The home directory the known directories expand against.
///
/// Debug builds accept `TOKENOWL_TEST_HOME` so the native end-to-end harness
/// can point the read-only scanners at a disposable tree. Release builds
/// ignore it. (Changing `USERPROFILE` instead would also move `WebView2`'s
/// environment and was observed to disable its CDP endpoint.)
fn dirs_home() -> PathBuf {
    if cfg!(debug_assertions)
        && let Some(value) = std::env::var_os("TOKENOWL_TEST_HOME")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    match std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from("."),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalUsageDayView {
    pub day_start_unix: i64,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub event_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalUsageSummaryView {
    pub days: Vec<LocalUsageDayView>,
    pub totals: LocalUsageDayView,
    pub source_counts: Vec<(String, i64)>,
}

/// Aggregated local usage for the trailing `days` (1..=365). Cost is
/// deliberately absent: no price table ships with the app, so any number
/// here would be invented.
#[tauri::command]
pub fn local_usage_summary(
    state: State<'_, Arc<AppRuntime>>,
    days: Option<u32>,
) -> Result<LocalUsageSummaryView, CommandError> {
    let days = days.unwrap_or(30).clamp(1, 365);
    let now = unix_seconds();
    let from = now.saturating_sub(u64::from(days) * 86_400);
    let repository = state.repository()?;
    let rows = repository.local_usage_daily(from, now)?;
    let mut totals = LocalUsageDayView {
        day_start_unix: 0,
        model: "total".to_owned(),
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        event_count: 0,
    };
    let view_rows = rows
        .into_iter()
        .map(|row| {
            totals.input_tokens += row.input_tokens;
            totals.output_tokens += row.output_tokens;
            totals.cache_read_tokens += row.cache_read_tokens;
            totals.cache_write_tokens += row.cache_write_tokens;
            totals.event_count += row.event_count;
            LocalUsageDayView {
                day_start_unix: row.day_start_unix,
                model: row.model,
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cache_read_tokens: row.cache_read_tokens,
                cache_write_tokens: row.cache_write_tokens,
                event_count: row.event_count,
            }
        })
        .collect();
    Ok(LocalUsageSummaryView {
        days: view_rows,
        totals,
        source_counts: repository.local_usage_counts()?,
    })
}

/// Explicit data removal: one source or everything. Local-only by design;
/// there is nothing to revoke remotely.
#[tauri::command]
pub fn local_usage_clear(
    state: State<'_, Arc<AppRuntime>>,
    source_id: Option<String>,
) -> Result<usize, CommandError> {
    let repository = state.repository()?;
    let removed = repository.clear_local_usage_events(source_id.as_deref())?;
    // A cleared source must be scannable from scratch again; otherwise its
    // files stay "already read" and the summary would remain empty until the
    // files change.
    clear_cursors(&repository, source_id.as_deref())?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::LocalUsageEvent;

    #[test]
    fn disabling_a_source_clears_only_its_events() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-usage-cmd-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        let event = |uuid: &str| LocalUsageEvent {
            source_event_id: uuid.to_owned(),
            occurred_at: "2026-11-10T09:00:00Z".to_owned(),
            session_id: Some("s".to_owned()),
            model: Some("m".to_owned()),
            project_ref: None,
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_estimate: None,
        };
        repository
            .insert_local_usage_events("claude-code", &[event("a"), event("b")], 1)
            .expect("insert");
        repository
            .insert_local_usage_events("codex", &[event("c")], 1)
            .expect("insert");
        assert_eq!(repository.local_usage_counts().expect("counts").len(), 2);
        assert_eq!(
            repository
                .clear_local_usage_events(Some("claude-code"))
                .expect("clear"),
            2,
            "only the named source's events go"
        );
        assert_eq!(
            repository.local_usage_counts().expect("counts"),
            vec![("codex".to_owned(), 1)]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn inserts_are_idempotent_per_source_event_id() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-usage-idem-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        let event = LocalUsageEvent {
            source_event_id: "same-uuid".to_owned(),
            occurred_at: "2026-11-10T09:00:00Z".to_owned(),
            session_id: None,
            model: Some("m".to_owned()),
            project_ref: None,
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_estimate: None,
        };
        let first = repository
            .insert_local_usage_events("claude-code", std::slice::from_ref(&event), 1)
            .expect("insert");
        let second = repository
            .insert_local_usage_events("claude-code", &[event], 2)
            .expect("re-insert");
        assert_eq!((first, second), (1, 0), "the replay inserts nothing");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn cursors_round_trip_and_can_be_cleared_per_source() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-usage-cursors-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        let cursor = ScanCursor {
            file_id: crate::usage::file_identity(std::path::Path::new(
                "C:/private/place/session.jsonl",
            )),
            offset: 128,
            signature: "head".to_owned(),
            anchor: "tail".to_owned(),
            tail_state: None,
        };
        save_cursors(&repository, "codex", std::slice::from_ref(&cursor)).expect("save");
        save_cursors(&repository, "claude-code", &[]).expect("save");
        let loaded = load_cursors(&repository).expect("load");
        assert_eq!(loaded.get("codex"), Some(&vec![cursor]));
        assert!(loaded.get("claude-code").is_some_and(Vec::is_empty));

        // The persisted identity is a hash, not the filesystem path.
        let raw = repository
            .get_setting(LOCAL_CURSORS_KEY)
            .expect("setting")
            .expect("value");
        assert!(
            !raw.to_string().contains("private"),
            "cursor storage must not carry the source path"
        );

        clear_cursors(&repository, Some("codex")).expect("clear one");
        assert!(
            !load_cursors(&repository)
                .expect("load")
                .contains_key("codex")
        );
        clear_cursors(&repository, None).expect("clear all");
        assert!(load_cursors(&repository).expect("load").is_empty());
        let _ = std::fs::remove_file(&path);
    }

    /// A parser is marked verified only after it has read real files on a
    /// real installation. Claude Code has; Codex and `OpenCode` have not, and
    /// matching the public schema is not the same thing.
    #[test]
    fn only_parsers_verified_on_a_real_installation_are_marked_verified() {
        let flags: Vec<(String, bool)> = known_sources()
            .into_iter()
            .map(|source| (source.id, source.verified))
            .collect();
        assert_eq!(
            flags,
            vec![
                ("claude-code".to_owned(), true),
                ("codex".to_owned(), false),
                ("opencode".to_owned(), false),
            ]
        );
    }

    #[test]
    fn unparsable_timestamps_are_rejected_not_silently_zeroed() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tokenowl-usage-ts-{}-{}.sqlite3",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        let runtime = AppRuntime::new(&path).expect("runtime");
        let repository = runtime.repository().expect("database");
        let event = LocalUsageEvent {
            source_event_id: "bad-ts".to_owned(),
            occurred_at: "next tuesday".to_owned(),
            session_id: None,
            model: None,
            project_ref: None,
            input_tokens: Some(1),
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_estimate: None,
        };
        assert!(
            repository
                .insert_local_usage_events("claude-code", &[event], 1)
                .is_err()
        );
        let _ = std::fs::remove_file(&path);
    }

    const CLAUDE_USAGE_LINE: &str = r#"{"type":"assistant","sessionId":"s-1","message":{"id":"msg_01","model":"m","role":"assistant","usage":{"input_tokens":320,"cache_creation_input_tokens":5,"cache_read_input_tokens":38,"output_tokens":11}},"uuid":"u-abc","timestamp":"2026-10-18T18:41:37.650Z"}"#;
    const CODEX_USAGE_LINE: &str = r#"{"timestamp":"2026-11-10T09:00:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"output_tokens":450},"total_token_usage":{"input_tokens":1200,"cached_input_tokens":300,"output_tokens":450}}}}"#;

    /// A disposable runtime plus a disposable home with one usage record in
    /// each known source directory, so a test can prove which sources a scan
    /// touched.
    struct Fixture {
        home: std::path::PathBuf,
        database: std::path::PathBuf,
        runtime: Arc<AppRuntime>,
    }

    impl Fixture {
        fn new(name: &str, enabled: &[&str]) -> Self {
            let unique = format!("{}-{}", std::process::id(), nanoid::nanoid!(6));
            let home = std::env::temp_dir().join(format!("tokenowl-usage-home-{name}-{unique}"));
            let project = claude_code::source_directory(&home).join("D--AI-TokenOwl");
            std::fs::create_dir_all(&project).expect("project dir");
            std::fs::write(
                project.join("session-1.jsonl"),
                format!("{CLAUDE_USAGE_LINE}\n"),
            )
            .expect("claude session");
            let day = codex::source_directory(&home)
                .join("2026")
                .join("11")
                .join("10");
            std::fs::create_dir_all(&day).expect("codex day dir");
            std::fs::write(
                day.join("rollout-abc.jsonl"),
                format!("{CODEX_USAGE_LINE}\n"),
            )
            .expect("codex session");

            let database =
                std::env::temp_dir().join(format!("tokenowl-usage-{name}-{unique}.sqlite3"));
            let runtime = Arc::new(AppRuntime::new(&database).expect("runtime"));
            runtime
                .repository()
                .expect("database")
                .set_setting(LOCAL_SOURCES_KEY, &serde_json::json!(enabled))
                .expect("enable sources");
            Self {
                home,
                database,
                runtime,
            }
        }

        fn counts(&self) -> Vec<(String, i64)> {
            self.runtime
                .repository()
                .expect("database")
                .local_usage_counts()
                .expect("counts")
        }

        fn cursors(&self) -> BTreeMap<String, Vec<ScanCursor>> {
            load_cursors(&self.runtime.repository().expect("database")).expect("cursors")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
            let _ = std::fs::remove_file(&self.database);
        }
    }

    /// Disabling a source must stop every path from reading it: the shared
    /// scan, the background loop, and a caller that names it explicitly.
    #[test]
    fn a_disabled_source_is_never_scanned_by_any_path() {
        let fixture = Fixture::new("disabled", &["claude-code"]);

        let views = scan_sources_blocking(&fixture.runtime, None, &fixture.home).expect("scan");
        assert_eq!(
            views
                .iter()
                .map(|view| view.source_id.as_str())
                .collect::<Vec<_>>(),
            vec!["claude-code"],
            "only the enabled source was scanned"
        );
        assert_eq!(views[0].new_events, 1);
        assert_eq!(fixture.counts(), vec![("claude-code".to_owned(), 1)]);
        assert!(
            !fixture.cursors().contains_key("codex"),
            "no cursor is persisted for a source that was never read"
        );

        let named = scan_sources_blocking(&fixture.runtime, Some("codex"), &fixture.home);
        assert!(
            matches!(&named, Err(CommandError::InvalidInput(message)) if message.contains("not enabled")),
            "naming a disabled source is refused, got {named:?}"
        );
        assert_eq!(fixture.counts(), vec![("claude-code".to_owned(), 1)]);
    }

    #[test]
    fn scan_cadence_is_clamped_to_the_light_refresh_band() {
        let fixture = Fixture::new("cadence", &["claude-code"]);
        let repository = fixture.runtime.repository().expect("database");
        assert_eq!(scan_interval(&fixture.runtime), Duration::from_secs(20));

        for (stored, expected) in [(5u64, 10u64), (25, 25), (120, 30)] {
            repository
                .set_setting(LOCAL_SCAN_INTERVAL_KEY, &serde_json::json!(stored))
                .expect("set cadence");
            assert_eq!(
                scan_interval(&fixture.runtime),
                Duration::from_secs(expected),
                "a stored {stored} settles on {expected}s"
            );
        }
        repository
            .set_setting(LOCAL_SCAN_INTERVAL_KEY, &serde_json::json!("whenever"))
            .expect("set cadence");
        assert_eq!(
            scan_interval(&fixture.runtime),
            Duration::from_secs(20),
            "a malformed value is the default, never an error"
        );

        assert_eq!(
            next_scan_delay(&fixture.runtime, 1),
            Duration::from_secs(20),
            "an enabled source keeps the configured cadence"
        );
        assert_eq!(
            next_scan_delay(&fixture.runtime, 0),
            LOCAL_SCAN_IDLE_INTERVAL,
            "with nothing enabled the loop only re-reads the opt-in setting"
        );
    }

    /// The scan button, the background loop, and enabling a source all share
    /// one gate: concurrent scans of the same source store each event once
    /// instead of reading the same bytes twice and racing their cursors.
    #[test]
    fn concurrent_scans_are_serialized_and_store_each_event_once() {
        let fixture = Fixture::new("serialized", &["claude-code", "codex"]);
        let (first, second) = tauri::async_runtime::block_on(async {
            tokio::join!(
                scan_sources_in(Arc::clone(&fixture.runtime), None, fixture.home.clone(),),
                scan_sources_in(Arc::clone(&fixture.runtime), None, fixture.home.clone(),),
            )
        });
        let first = first.expect("first scan");
        let second = second.expect("second scan");
        let stored: usize = [&first, &second]
            .iter()
            .flat_map(|views| views.iter().map(|view| view.new_events))
            .sum();
        assert_eq!(
            stored, 2,
            "each of the two records is stored exactly once across both scans: {first:?} / {second:?}"
        );
        assert_eq!(
            fixture.counts(),
            vec![("claude-code".to_owned(), 1), ("codex".to_owned(), 1)]
        );
        assert_eq!(fixture.cursors().len(), 2, "one cursor set per source");
    }
}
