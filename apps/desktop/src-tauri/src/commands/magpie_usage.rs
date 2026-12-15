//! Optional Magpie Gateway activity commands. Disabled by default; every
//! failure is local to these commands and cannot affect startup, refresh, or
//! the local agent usage pipeline.

use super::{AppRuntime, Arc, State, unix_seconds};
use crate::importers::paths::PathResolver;
use crate::storage::{RequestActivityFilter, RequestActivitySummary};
use crate::usage::ScanCursor;
use crate::usage::magpie::{
    self, MagpieAggregate, MagpieClient, MagpieError, MagpieErrorCode, MagpieFeed, SOURCE_ID,
    validate_base_url,
};
use serde::Serialize;
use serde_json::json;

const ENABLED_KEY: &str = "magpie_enabled";
const BASE_URL_KEY: &str = "magpie_base_url";
const LAST_SYNC_KEY: &str = "magpie_last_sync_at";
const DEFAULT_DAYS: u32 = 30;
const MAX_DAYS: u32 = 366;
/// Gateway events are kept for the same one-year horizon as local history.
const REQUEST_EVENT_RETENTION_SECS: u64 = 366 * 86_400;
const MAX_REQUEST_EVENTS: i64 = 250_000;
const HISTORY_PAGE_SIZE: usize = 500;
const MAX_HISTORY_PAGES: usize = 200;
const HISTORY_PERIODS: &[&str] = &["7d", "30d"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieSettingsView {
    pub enabled: bool,
    pub base_url: Option<String>,
    /// True when `~/.config/magpie/usage.jsonl` exists; the ledger can be
    /// read directly when no HTTP address is configured.
    pub ledger_detected: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieSyncResult {
    pub applied: usize,
    pub pages: usize,
    /// `http`, `backfill`, or `ledger`.
    pub mode: String,
    /// True when this call only established the `cursor=now` baseline.
    pub baseline: bool,
    /// The last cursor committed. `None` before a feed has ever advanced.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAggregateView {
    pub period: Option<String>,
    pub since: Option<String>,
    pub calls: Option<u64>,
    pub errors: Option<u64>,
    pub retried: Option<u64>,
    pub canceled: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost_estimate: Option<f64>,
    pub credits: Option<f64>,
    pub ttft_ms: Option<u64>,
    pub timed: Option<u64>,
    pub fetched_at: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieRequestView {
    pub occurred_at: String,
    pub agent: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub requested_model: Option<String>,
    pub served_model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost_estimate: Option<f64>,
    pub currency: Option<String>,
    pub latency_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub first_text_ms: Option<u64>,
    pub status: Option<String>,
    pub retry_count: Option<u64>,
    pub provenance: Option<String>,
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
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieFacetsView {
    pub agents: Vec<String>,
    pub providers: Vec<String>,
    pub models: Vec<String>,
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
    pub reasoning_tokens: u64,
    pub cost_estimate: Option<f64>,
    pub currency: Option<String>,
    pub last_event_at: Option<u64>,
    pub latency_ms_total: u64,
    pub latency_count: u64,
    pub ttft_ms_total: u64,
    pub ttft_count: u64,
    pub cursor: Option<String>,
    /// `uninitialized`, `file`, or `ok`.
    pub cursor_state: String,
    pub last_sync_at: Option<u64>,
    pub aggregate: Option<MagpieAggregateView>,
    pub facets: MagpieFacetsView,
    pub requests: Vec<MagpieRequestView>,
    pub days: Vec<MagpieActivityDayView>,
}

fn storage_error() -> MagpieError {
    MagpieError::new(MagpieErrorCode::Storage, "local storage failed")
}

fn malformed(message: &'static str) -> MagpieError {
    MagpieError::new(MagpieErrorCode::MalformedFeed, message)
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

fn last_sync_at(repository: &crate::storage::LocalRepository) -> Option<u64> {
    repository
        .get_setting(LAST_SYNC_KEY)
        .ok()
        .flatten()
        .and_then(|value| value.as_u64())
}

fn mark_synced(repository: &crate::storage::LocalRepository, now: u64) -> Result<(), MagpieError> {
    repository
        .set_setting(LAST_SYNC_KEY, &json!(now))
        .map_err(|_| storage_error())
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
                "enter the literal loopback address Magpie is listening on",
            ));
        }
        None => None,
    };
    if let Some(url) = normalized.as_deref() {
        repository
            .set_setting(BASE_URL_KEY, &json!(url))
            .map_err(|_| storage_error())?;
    } else if ledger_detected {
        // Clearing the address switches back to the detected local ledger
        // instead of silently retaining the old HTTP endpoint.
        repository
            .set_setting(BASE_URL_KEY, &serde_json::Value::Null)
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

fn require_enabled(settings: &MagpieSettingsView) -> Result<(), MagpieError> {
    if settings.enabled {
        Ok(())
    } else {
        Err(MagpieError::new(
            MagpieErrorCode::Disabled,
            "Magpie ledger sync is disabled",
        ))
    }
}

fn base_url(settings: &MagpieSettingsView) -> Result<String, MagpieError> {
    settings.base_url.clone().ok_or_else(|| {
        MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "enter the literal loopback address Magpie is listening on",
        )
    })
}

async fn save_aggregate(
    state: &Arc<AppRuntime>,
    client: &MagpieClient,
    now: u64,
) -> Result<(), MagpieError> {
    let aggregate = client.fetch_usage().await?;
    let period = aggregate.period.clone().unwrap_or_else(|| "30d".to_owned());
    let repository = state.repository().map_err(|_| storage_error())?;
    repository
        .save_request_aggregate(SOURCE_ID, &period, &aggregate, now)
        .map_err(|_| storage_error())
}

fn store_baseline(
    repository: &crate::storage::LocalRepository,
    next: &str,
    now: u64,
) -> Result<(), MagpieError> {
    repository
        .apply_request_feed(
            SOURCE_ID,
            &MagpieFeed {
                events: Vec::new(),
                tombstones: Vec::new(),
                next_cursor: Some(next.to_owned()),
                has_more: false,
                total: None,
            },
            now,
        )
        .map_err(|_| storage_error())?;
    Ok(())
}

/// One user-triggered incremental sync over the gateway cursor feed. Each
/// page's events, tombstones, and cursor commit together; a rejected cursor
/// returns `MAGPIE_FEED_RESET_REQUIRED` without advancing it.
#[tauri::command]
pub async fn magpie_sync(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSyncResult, MagpieError> {
    let settings = settings(&state)?;
    require_enabled(&settings)?;
    if let Some(base_url) = settings.base_url.clone() {
        let runtime = Arc::clone(state.inner());
        return sync_http(&runtime, &base_url).await;
    }
    if let Some(path) = PathResolver::from_env().magpie_ledger() {
        let runtime = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || sync_ledger(&runtime, &path))
            .await
            .map_err(|_| {
                MagpieError::new(MagpieErrorCode::Storage, "Magpie ledger scan failed")
            })?;
    }
    Err(MagpieError::new(
        MagpieErrorCode::InvalidUrl,
        "enter the literal loopback address Magpie is listening on",
    ))
}

async fn sync_http(
    state: &Arc<AppRuntime>,
    base_url: &str,
) -> Result<MagpieSyncResult, MagpieError> {
    let client = MagpieClient::new(base_url)?;
    client.hello().await?;
    let repository = state.repository().map_err(|_| storage_error())?;
    let now = unix_seconds();
    save_aggregate(state, &client, now).await?;

    let stored = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?
        .filter(|cursor| !cursor.starts_with('{'));
    let Some(mut cursor) = stored else {
        let feed = client.fetch_feed(None).await?;
        let next = feed
            .next_cursor
            .clone()
            .ok_or_else(|| malformed("Magpie cursor baseline returned no next cursor"))?;
        store_baseline(&repository, &next, now)?;
        mark_synced(&repository, now)?;
        return Ok(MagpieSyncResult {
            applied: 0,
            pages: 1,
            mode: "http".to_owned(),
            baseline: true,
            cursor: Some(next),
        });
    };

    let mut applied = 0usize;
    let mut pages = 0usize;
    for _ in 0..magpie::MAX_PAGES_PER_SYNC {
        let feed = client.fetch_feed(Some(&cursor)).await?;
        let next = feed
            .next_cursor
            .clone()
            .ok_or_else(|| malformed("Magpie cursor feed returned no next cursor"))?;
        let has_more = feed.has_more;
        applied += repository
            .apply_request_feed(SOURCE_ID, &feed, now)
            .map_err(|_| storage_error())?;
        pages += 1;
        if !has_more || next == cursor {
            cursor = next;
            break;
        }
        cursor = next;
    }
    mark_synced(&repository, now)?;
    let _ = repository.prune_request_events(now, REQUEST_EVENT_RETENTION_SECS, MAX_REQUEST_EVENTS);
    Ok(MagpieSyncResult {
        applied,
        pages,
        mode: "http".to_owned(),
        baseline: false,
        cursor: Some(cursor),
    })
}

/// Explicitly re-establishes the cursor at `now` after Magpie rejects the
/// stored cursor. No historical rows are fetched here.
#[tauri::command]
pub async fn magpie_reset_cursor(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSyncResult, MagpieError> {
    let settings = settings(&state)?;
    require_enabled(&settings)?;
    let base_url = base_url(&settings)?;
    let client = MagpieClient::new(&base_url)?;
    client.hello().await?;
    let now = unix_seconds();
    let feed = client.fetch_feed(None).await?;
    let next = feed
        .next_cursor
        .clone()
        .ok_or_else(|| malformed("Magpie cursor baseline returned no next cursor"))?;
    let repository = state.repository().map_err(|_| storage_error())?;
    store_baseline(&repository, &next, now)?;
    mark_synced(&repository, now)?;
    Ok(MagpieSyncResult {
        applied: 0,
        pages: 1,
        mode: "http".to_owned(),
        baseline: true,
        cursor: Some(next),
    })
}

/// Explicit historical backfill through the paged history view. Only runs
/// when the user asks; the default cursor baseline never walks history.
#[tauri::command]
pub async fn magpie_backfill(
    period: Option<String>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieSyncResult, MagpieError> {
    let settings = settings(&state)?;
    require_enabled(&settings)?;
    let period = period.unwrap_or_else(|| "30d".to_owned());
    if !HISTORY_PERIODS.contains(&period.as_str()) {
        return Err(MagpieError::new(
            MagpieErrorCode::InvalidInput,
            "backfill period must be 7d or 30d",
        ));
    }
    let base_url = base_url(&settings)?;
    let client = MagpieClient::new(&base_url)?;
    client.hello().await?;
    let repository = state.repository().map_err(|_| storage_error())?;
    let now = unix_seconds();
    save_aggregate(&state, &client, now).await?;

    let mut applied = 0usize;
    let mut pages = 0usize;
    let mut offset = 0usize;
    while pages < MAX_HISTORY_PAGES {
        let page = client
            .fetch_history_page(&period, offset, HISTORY_PAGE_SIZE)
            .await?;
        let received = page.events.len();
        applied += repository
            .apply_request_feed(SOURCE_ID, &page, now)
            .map_err(|_| storage_error())?;
        pages += 1;
        offset += received;
        let done = received == 0
            || page.total.is_some_and(|total| offset as u64 >= total)
            || received < HISTORY_PAGE_SIZE;
        if done {
            break;
        }
    }

    let stored = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?;
    let baseline = if let Some(cursor) = stored.filter(|cursor| !cursor.starts_with('{')) {
        mark_synced(&repository, now)?;
        (false, Some(cursor))
    } else {
        let feed = client.fetch_feed(None).await?;
        let next = feed
            .next_cursor
            .clone()
            .ok_or_else(|| malformed("Magpie cursor baseline returned no next cursor"))?;
        store_baseline(&repository, &next, now)?;
        mark_synced(&repository, now)?;
        (true, Some(next))
    };
    let _ = repository.prune_request_events(now, REQUEST_EVENT_RETENTION_SECS, MAX_REQUEST_EVENTS);
    Ok(MagpieSyncResult {
        applied,
        pages,
        mode: "backfill".to_owned(),
        baseline: baseline.0,
        cursor: baseline.1,
    })
}

/// Reads the local JSONL ledger from its persisted byte cursor to EOF. Used
/// only when no HTTP address is configured.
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
        if let Some(cursor) = cursor_json.as_deref() {
            repository
                .apply_request_feed(
                    SOURCE_ID,
                    &MagpieFeed {
                        events: Vec::new(),
                        tombstones: Vec::new(),
                        next_cursor: Some(cursor.to_owned()),
                        has_more: false,
                        total: None,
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
                        has_more: false,
                        total: None,
                    },
                    unix_seconds(),
                )
                .map_err(|_| storage_error())?;
            applied += chunk.len();
        }
    }
    let now = unix_seconds();
    mark_synced(&repository, now)?;
    let _ = repository.prune_request_events(now, REQUEST_EVENT_RETENTION_SECS, MAX_REQUEST_EVENTS);
    Ok(MagpieSyncResult {
        applied,
        pages: chunks.len().max(1),
        mode: "ledger".to_owned(),
        baseline: false,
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

fn u64_or_zero(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn opt_u64(value: Option<i64>) -> Option<u64> {
    value.and_then(|number| u64::try_from(number).ok())
}

fn aggregate_view(aggregate: MagpieAggregate, fetched_at: u64) -> MagpieAggregateView {
    MagpieAggregateView {
        period: aggregate.period,
        since: aggregate.since,
        calls: aggregate.calls,
        errors: aggregate.errors,
        retried: aggregate.retried,
        canceled: aggregate.canceled,
        input_tokens: aggregate.input_tokens,
        output_tokens: aggregate.output_tokens,
        cache_read_tokens: aggregate.cache_read_tokens,
        cache_write_tokens: aggregate.cache_write_tokens,
        reasoning_tokens: aggregate.reasoning_tokens,
        cost_estimate: aggregate.cost_estimate,
        credits: aggregate.credits,
        ttft_ms: aggregate.ttft_ms,
        timed: aggregate.timed,
        fetched_at,
    }
}

#[tauri::command]
pub fn magpie_activity(
    days: Option<u32>,
    agent: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    limit: Option<i64>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<MagpieActivityView, MagpieError> {
    let days = days.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS);
    let now = unix_seconds();
    let from = now.saturating_sub(u64::from(days) * 86_400);
    let to = now.saturating_add(1);
    let repository = state.repository().map_err(|_| storage_error())?;
    let filter = RequestActivityFilter {
        agent: agent.filter(|value| !value.trim().is_empty()),
        provider: provider.filter(|value| !value.trim().is_empty()),
        model: model.filter(|value| !value.trim().is_empty()),
    };
    let summary: RequestActivitySummary = repository
        .request_activity_summary_filtered(SOURCE_ID, from, to, &filter)
        .map_err(|_| storage_error())?;
    let requests = repository
        .request_activity_events_filtered(SOURCE_ID, from, to, &filter, limit.unwrap_or(100), 0)
        .map_err(|_| storage_error())?
        .into_iter()
        .map(|row| MagpieRequestView {
            occurred_at: row.occurred_at,
            agent: row.agent,
            provider: row.provider,
            model: row.model,
            requested_model: row.requested_model,
            served_model: row.served_model,
            input_tokens: opt_u64(row.input_tokens),
            output_tokens: opt_u64(row.output_tokens),
            cache_read_tokens: opt_u64(row.cache_read_tokens),
            cache_write_tokens: opt_u64(row.cache_write_tokens),
            reasoning_tokens: opt_u64(row.reasoning_tokens),
            cost_estimate: row.cost_estimate,
            currency: row.currency,
            latency_ms: opt_u64(row.latency_ms),
            ttft_ms: opt_u64(row.ttft_ms),
            first_text_ms: opt_u64(row.first_text_ms),
            status: row.status,
            retry_count: opt_u64(row.retry_count),
            provenance: row.provenance,
        })
        .collect();
    let facets = repository
        .request_activity_facets(SOURCE_ID, from, to)
        .map_err(|_| storage_error())?;
    let cursor = repository
        .request_event_cursor(SOURCE_ID)
        .map_err(|_| storage_error())?;
    let cursor_state = match cursor.as_deref() {
        None => "uninitialized",
        Some(value) if value.starts_with('{') => "file",
        Some(_) => "ok",
    }
    .to_owned();
    let aggregate = repository
        .request_aggregate(SOURCE_ID, "30d")
        .map_err(|_| storage_error())?
        .map(|(aggregate, fetched_at)| aggregate_view(aggregate, fetched_at));
    Ok(MagpieActivityView {
        from,
        to,
        request_count: u64_or_zero(summary.request_count),
        input_tokens: u64_or_zero(summary.input_tokens),
        output_tokens: u64_or_zero(summary.output_tokens),
        cache_read_tokens: u64_or_zero(summary.cache_read_tokens),
        cache_write_tokens: u64_or_zero(summary.cache_write_tokens),
        reasoning_tokens: u64_or_zero(summary.reasoning_tokens),
        cost_estimate: summary.cost_estimate,
        currency: summary.currency,
        last_event_at: opt_u64(summary.last_event_at),
        latency_ms_total: u64_or_zero(summary.latency_ms_total),
        latency_count: u64_or_zero(summary.latency_count),
        ttft_ms_total: u64_or_zero(summary.ttft_ms_total),
        ttft_count: u64_or_zero(summary.ttft_count),
        cursor,
        cursor_state,
        last_sync_at: last_sync_at(&repository),
        aggregate,
        facets: MagpieFacetsView {
            agents: facets.agents,
            providers: facets.providers,
            models: facets.models,
        },
        requests,
        days: summary
            .days
            .into_iter()
            .map(|day| MagpieActivityDayView {
                day_start_unix: u64_or_zero(day.day_start_unix),
                request_count: u64_or_zero(day.request_count),
                input_tokens: u64_or_zero(day.input_tokens),
                output_tokens: u64_or_zero(day.output_tokens),
                cache_read_tokens: u64_or_zero(day.cache_read_tokens),
                cache_write_tokens: u64_or_zero(day.cache_write_tokens),
                reasoning_tokens: u64_or_zero(day.reasoning_tokens),
            })
            .collect(),
    })
}
