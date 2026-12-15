//! Optional Magpie Gateway ledger commands. Disabled by default; every
//! failure is local to these commands and cannot affect startup, refresh, or
//! the local agent usage pipeline.

use super::{AppRuntime, Arc, State, unix_seconds};
use crate::importers::paths::PathResolver;
use crate::storage::RequestActivitySummary;
use crate::usage::ScanCursor;
use crate::usage::magpie::{
    self, MagpieClient, MagpieError, MagpieErrorCode, MagpieFeed, SOURCE_ID, validate_base_url,
};
use serde::Serialize;
use serde_json::json;

const ENABLED_KEY: &str = "magpie_enabled";
const BASE_URL_KEY: &str = "magpie_base_url";
const DEFAULT_DAYS: u32 = 30;
const MAX_DAYS: u32 = 366;
/// Gateway events are kept for the same one-year horizon as local history.
const REQUEST_EVENT_RETENTION_SECS: u64 = 366 * 86_400;
const MAX_REQUEST_EVENTS: i64 = 250_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieSettingsView {
    pub enabled: bool,
    pub base_url: Option<String>,
    /// True when `~/.config/magpie/usage.jsonl` exists; the ledger is then
    /// read directly and no HTTP address is needed.
    pub ledger_detected: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieSyncResult {
    pub applied: usize,
    pub pages: usize,
    /// `ledger` for the local JSONL file, `http` for the optional gateway
    /// feed.
    pub mode: String,
    /// The last cursor committed. `None` before a feed has ever advanced.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieActivityDayView {
    pub day_start_unix: u64,
    pub request_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieActivityView {
    pub from: u64,
    pub to: u64,
    pub request_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_estimate: Option<f64>,
    pub currency: Option<String>,
    pub last_event_at: Option<u64>,
    pub cursor: Option<String>,
    pub days: Vec<MagpieActivityDayView>,
}

fn storage_error() -> MagpieError {
    MagpieError::new(MagpieErrorCode::Storage, "local storage failed")
}

fn settings(state: &AppRuntime) -> Result<MagpieSettingsView, MagpieError> {
    let repository = state.repository().map_err(|_| storage_error())?;
    let enabled = repository
        .get_setting(ENABLED_KEY)
        .map_err(|_| storage_error())?
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let base_url = repository
        .get_setting(BASE_URL_KEY)
        .map_err(|_| storage_error())?
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|value| !value.is_empty());
    Ok(MagpieSettingsView {
        enabled,
        base_url,
        ledger_detected: PathResolver::from_env().magpie_ledger().is_some(),
    })
}

#[tauri::command]
pub fn magpie_settings_get(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSettingsView, MagpieError> {
    settings(&state)
}

#[tauri::command]
pub fn magpie_settings_set(
    enabled: bool,
    base_url: Option<String>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSettingsView, MagpieError> {
    let repository = state.repository().map_err(|_| storage_error())?;
    let ledger_detected = PathResolver::from_env().magpie_ledger().is_some();
    let normalized = match base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        Some(url) => Some(validate_base_url(url)?),
        None if enabled && !ledger_detected => {
            return Err(MagpieError::new(
                MagpieErrorCode::InvalidUrl,
                "no local Magpie ledger was found; enter the loopback address Magpie is listening on",
            ));
        }
        None => None,
    };
    if let Some(url) = normalized.as_deref() {
        repository
            .set_setting(BASE_URL_KEY, &json!(url))
            .map_err(|_| storage_error())?;
    }
    repository
        .set_setting(ENABLED_KEY, &json!(enabled))
        .map_err(|_| storage_error())?;
    Ok(MagpieSettingsView {
        enabled,
        base_url: normalized.or_else(|| settings(&state).ok().and_then(|view| view.base_url)),
        ledger_detected,
    })
}

/// One user-triggered incremental sync. The feed is fetched page by page and
/// each page's events, tombstones, and cursor commit together; stopping
/// Magpie or losing the connection only fails this command.
#[tauri::command]
pub async fn magpie_sync(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSyncResult, MagpieError> {
    let settings = settings(&state)?;
    if !settings.enabled {
        return Err(MagpieError::new(
            MagpieErrorCode::Disabled,
            "Magpie ledger sync is disabled",
        ));
    }
    // A running Magpie writes an append-only local ledger. Prefer it: the
    // gateway's HTTP surface serves inference only and has no usage feed.
    if let Some(path) = PathResolver::from_env().magpie_ledger() {
        let runtime = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || sync_ledger(&runtime, &path))
            .await
            .map_err(|_| {
                MagpieError::new(MagpieErrorCode::Storage, "Magpie ledger scan failed")
            })?;
    }
    let base_url = settings.base_url.ok_or_else(|| {
        MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "enter the loopback address Magpie is listening on",
        )
    })?;
    let client = MagpieClient::new(&base_url)?;
    client.hello().await?;

    let repository = state.repository().map_err(|_| storage_error())?;
    let mut cursor = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?;
    let mut applied = 0usize;
    let mut pages = 0usize;
    for _ in 0..magpie::MAX_PAGES_PER_SYNC {
        let feed = client.fetch(cursor.as_deref()).await?;
        let next = feed.next_cursor.clone();
        applied += repository
            .apply_request_feed(SOURCE_ID, &feed, unix_seconds())
            .map_err(|_| storage_error())?;
        pages += 1;
        if next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    let _ = repository.prune_request_events(
        unix_seconds(),
        REQUEST_EVENT_RETENTION_SECS,
        MAX_REQUEST_EVENTS,
    );
    Ok(MagpieSyncResult {
        applied,
        pages,
        mode: "http".to_owned(),
        cursor,
    })
}

/// Reads the local JSONL ledger from its persisted byte cursor to EOF. Events
/// are written in bounded transactions; only the final transaction advances
/// the cursor, so a crash mid-scan re-reads the rest idempotently.
fn sync_ledger(
    state: &AppRuntime,
    path: &std::path::Path,
) -> Result<MagpieSyncResult, MagpieError> {
    let repository = state.repository().map_err(|_| storage_error())?;
    let stored = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?;
    let cursor: Option<ScanCursor> = stored
        .as_deref()
        .and_then(|value| serde_json::from_str(value).ok());
    let scan = magpie::scan_ledger(path, cursor.as_ref());
    let cursor_json = scan
        .cursor
        .as_ref()
        .and_then(|value| serde_json::to_string(value).ok());
    let chunks: Vec<&[crate::usage::magpie::RequestEvent]> = scan.events.chunks(2_000).collect();
    let mut applied = 0usize;
    if chunks.is_empty() {
        // Persist a cursor that advanced over blank/malformed lines without
        // inventing an event.
        if let Some(cursor) = cursor_json.as_deref() {
            repository
                .apply_request_feed(
                    SOURCE_ID,
                    &MagpieFeed {
                        events: Vec::new(),
                        tombstones: Vec::new(),
                        next_cursor: Some(cursor.to_owned()),
                    },
                    unix_seconds(),
                )
                .map_err(|_| storage_error())?;
        }
    } else {
        for (index, chunk) in chunks.iter().enumerate() {
            let last = index + 1 == chunks.len();
            repository
                .apply_request_feed(
                    SOURCE_ID,
                    &MagpieFeed {
                        events: chunk.to_vec(),
                        tombstones: Vec::new(),
                        next_cursor: last.then(|| cursor_json.clone()).flatten(),
                    },
                    unix_seconds(),
                )
                .map_err(|_| storage_error())?;
            applied += chunk.len();
        }
    }
    let _ = repository.prune_request_events(
        unix_seconds(),
        REQUEST_EVENT_RETENTION_SECS,
        MAX_REQUEST_EVENTS,
    );
    Ok(MagpieSyncResult {
        applied,
        pages: chunks.len().max(1),
        mode: "ledger".to_owned(),
        cursor: repository
            .request_event_cursor(SOURCE_ID)
            .map_err(|_| storage_error())?,
    })
}

#[tauri::command]
pub fn magpie_clear(state: State<'_, Arc<AppRuntime>>) -> Result<usize, MagpieError> {
    let repository = state.repository().map_err(|_| storage_error())?;
    repository
        .clear_request_events(SOURCE_ID)
        .map_err(|_| storage_error())
}

#[tauri::command]
pub fn magpie_activity(
    days: Option<u32>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieActivityView, MagpieError> {
    let days = days.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS);
    let now = unix_seconds();
    let from = now.saturating_sub(u64::from(days) * 86_400);
    let repository = state.repository().map_err(|_| storage_error())?;
    let summary: RequestActivitySummary = repository
        .request_activity_summary(SOURCE_ID, from, now.saturating_add(1))
        .map_err(|_| storage_error())?;
    let cursor = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?;
    Ok(MagpieActivityView {
        from,
        to: now,
        request_count: u64::try_from(summary.request_count).unwrap_or(0),
        input_tokens: u64::try_from(summary.input_tokens).unwrap_or(0),
        output_tokens: u64::try_from(summary.output_tokens).unwrap_or(0),
        cache_read_tokens: u64::try_from(summary.cache_read_tokens).unwrap_or(0),
        cache_write_tokens: u64::try_from(summary.cache_write_tokens).unwrap_or(0),
        cost_estimate: summary.cost_estimate,
        currency: summary.currency,
        last_event_at: summary
            .last_event_at
            .and_then(|value| u64::try_from(value).ok()),
        cursor,
        days: summary
            .days
            .into_iter()
            .map(|day| MagpieActivityDayView {
                day_start_unix: u64::try_from(day.day_start_unix).unwrap_or(0),
                request_count: u64::try_from(day.request_count).unwrap_or(0),
                input_tokens: u64::try_from(day.input_tokens).unwrap_or(0),
                output_tokens: u64::try_from(day.output_tokens).unwrap_or(0),
                cache_read_tokens: u64::try_from(day.cache_read_tokens).unwrap_or(0),
                cache_write_tokens: u64::try_from(day.cache_write_tokens).unwrap_or(0),
            })
            .collect(),
    })
}
