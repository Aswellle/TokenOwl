//! Optional Magpie Gateway request ledger connector.
//!
//! Magpie is only ever reached at a literal loopback address supplied by the
//! user. There is no discovery, port scanning, redirect following, or LAN /
//! public fallback. The connector is disabled by default and a missing or
//! stopped Magpie instance must never affect `TokenOwl` startup or the existing
//! quota pipeline.
//!
//! The gateway feed is cursor-based and transactional: events, tombstones and
//! the next cursor are applied in one SQLite transaction by the storage layer.
//! This module only fetches and parses; it never writes.

use crate::importers::normalize::is_loopback_host;
use crate::networking::{HttpClient, HttpClientConfig};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use url::Url;

pub const SOURCE_ID: &str = "magpie";
pub const MAX_EVENTS_PER_PAGE: usize = 1_000;
pub const MAX_PAGES_PER_SYNC: usize = 10;
const MAX_FIELD_CHARS: usize = 128;
/// Magpie's append-only ledger can exceed the 64 MiB session-file cap.
const MAX_LEDGER_BYTES: u64 = 512 * 1024 * 1024;

/// One request as reported by the gateway. Missing fields stay `None`; they
/// are never inferred from other values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestEvent {
    pub source_event_id: String,
    pub occurred_at: String,
    /// Kept for older rows; Magpie account labels are private identifiers and
    /// are never mapped into this field.
    pub account_ref: Option<String>,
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
    pub retry_count: Option<u64>,
    pub status: Option<String>,
    pub provenance: Option<String>,
}

/// One page of the gateway's cursor feed.
#[derive(Debug, Clone, PartialEq)]
pub struct MagpieFeed {
    pub events: Vec<RequestEvent>,
    pub tombstones: Vec<String>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub total: Option<u64>,
}

/// Aggregate payload from Magpie's `/v1/magpie/usage`. Every field stays
/// optional: a missing counter is unknown, never zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAggregate {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagpieErrorCode {
    Disabled,
    InvalidUrl,
    NotLoopback,
    IdentityMismatch,
    Unreachable,
    HttpStatus,
    MalformedFeed,
    /// The gateway rejected the stored cursor (HTTP 400/410). The cursor was
    /// not advanced; the caller must re-baseline explicitly.
    FeedReset,
    Unsupported,
    InvalidInput,
    Storage,
}

impl MagpieErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "MAGPIE_DISABLED",
            Self::InvalidUrl => "MAGPIE_INVALID_URL",
            Self::NotLoopback => "MAGPIE_NOT_LOOPBACK",
            Self::IdentityMismatch => "MAGPIE_IDENTITY_MISMATCH",
            Self::Unreachable => "MAGPIE_UNREACHABLE",
            Self::HttpStatus => "MAGPIE_HTTP_STATUS",
            Self::MalformedFeed => "MAGPIE_MALFORMED_FEED",
            Self::FeedReset => "MAGPIE_FEED_RESET_REQUIRED",
            Self::Unsupported => "MAGPIE_UNSUPPORTED",
            Self::InvalidInput => "MAGPIE_INVALID_INPUT",
            Self::Storage => "MAGPIE_STORAGE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MagpieError {
    pub code: MagpieErrorCode,
    pub message: String,
}

impl MagpieError {
    pub fn new(code: MagpieErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MagpieError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MagpieError {}

impl Serialize for MagpieError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("MagpieError", 2)?;
        state.serialize_field("code", self.code.as_str())?;
        state.serialize_field("message", &self.message)?;
        state.end()
    }
}

/// Validates the gateway base URL. Only literal loopback hosts are accepted:
/// `localhost` is deliberately rejected because it can be re-resolved.
pub fn validate_base_url(raw: &str) -> Result<String, MagpieError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| {
        MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "Magpie address must be an absolute URL",
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "Magpie address must use http or https",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "Magpie address must not embed credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(MagpieError::new(
            MagpieErrorCode::InvalidUrl,
            "Magpie address must not contain a query or fragment",
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        MagpieError::new(MagpieErrorCode::InvalidUrl, "Magpie address needs a host")
    })?;
    if !is_loopback_host(host) {
        return Err(MagpieError::new(
            MagpieErrorCode::NotLoopback,
            "Magpie must be a literal loopback address such as http://127.0.0.1:8787",
        ));
    }
    let mut url = parsed.to_string();
    while url.ends_with('/') {
        url.pop();
    }
    Ok(url)
}

pub struct MagpieClient {
    base_url: String,
    http: HttpClient,
}

impl MagpieClient {
    pub fn new(base_url: &str) -> Result<Self, MagpieError> {
        let base_url = validate_base_url(base_url)?;
        let http = HttpClient::new(HttpClientConfig {
            timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(3),
            max_response_bytes: 4 * 1024 * 1024,
            follow_redirects: false,
            ..HttpClientConfig::default()
        })
        .map_err(|_| {
            MagpieError::new(
                MagpieErrorCode::Unreachable,
                "could not build the HTTP client",
            )
        })?;
        Ok(Self { base_url, http })
    }

    /// Confirms that the loopback service really is Magpie before reading any
    /// usage data. A local server that cannot identify itself is refused.
    pub async fn hello(&self) -> Result<(), MagpieError> {
        let response = self
            .http
            .direct()
            .send_capped(
                self.http
                    .direct()
                    .get(format!("{}/api/hello", self.base_url)),
            )
            .await
            .map_err(|_| {
                MagpieError::new(MagpieErrorCode::Unreachable, "Magpie did not respond")
            })?;
        if response.status != 200 {
            return Err(MagpieError::new(
                MagpieErrorCode::HttpStatus,
                format!("Magpie /api/hello returned HTTP {}", response.status),
            ));
        }
        let value: Value = serde_json::from_str(&response.body).map_err(|_| {
            MagpieError::new(
                MagpieErrorCode::IdentityMismatch,
                "Magpie /api/hello is not JSON",
            )
        })?;
        let identity = ["name", "service", "app"]
            .into_iter()
            .filter_map(|key| value.get(key).and_then(Value::as_str))
            .any(|value| value.eq_ignore_ascii_case("magpie"));
        if !identity {
            return Err(MagpieError::new(
                MagpieErrorCode::IdentityMismatch,
                "the loopback service did not identify itself as Magpie",
            ));
        }
        Ok(())
    }

    async fn get_json(&self, url: Url, feed: bool) -> Result<Value, MagpieError> {
        let response = self
            .http
            .direct()
            .send_capped(self.http.direct().get(url))
            .await
            .map_err(|_| {
                MagpieError::new(MagpieErrorCode::Unreachable, "Magpie did not respond")
            })?;
        if response.status != 200 {
            let code = if feed && matches!(response.status, 400 | 410) {
                MagpieErrorCode::FeedReset
            } else if response.status == 404 {
                MagpieErrorCode::Unsupported
            } else {
                MagpieErrorCode::HttpStatus
            };
            return Err(MagpieError::new(
                code,
                format!("Magpie returned HTTP {}", response.status),
            ));
        }
        serde_json::from_str(&response.body).map_err(|_| {
            MagpieError::new(
                MagpieErrorCode::MalformedFeed,
                "Magpie response is not valid JSON",
            )
        })
    }

    /// Reads the cursor feed. `None` asks Magpie for a fresh baseline at
    /// `cursor=now` (no historical rows); a stored opaque cursor returns only
    /// rows and tombstones that happened after it.
    pub async fn fetch_feed(&self, cursor: Option<&str>) -> Result<MagpieFeed, MagpieError> {
        let mut url = Url::parse(&format!("{}/v1/magpie/usage/requests", self.base_url))
            .map_err(|_| MagpieError::new(MagpieErrorCode::InvalidUrl, "invalid Magpie address"))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &MAX_EVENTS_PER_PAGE.to_string());
            query.append_pair(
                "cursor",
                cursor.filter(|value| !value.is_empty()).unwrap_or("now"),
            );
        }
        let value = self.get_json(url, true).await?;
        Ok(parse_feed_value(&value))
    }

    /// Reads the aggregate usage summary. Only whitelisted counters are kept.
    pub async fn fetch_usage(&self) -> Result<MagpieAggregate, MagpieError> {
        let url = Url::parse(&format!("{}/v1/magpie/usage", self.base_url))
            .map_err(|_| MagpieError::new(MagpieErrorCode::InvalidUrl, "invalid Magpie address"))?;
        let value = self.get_json(url, false).await?;
        Ok(parse_aggregate_value(&value))
    }

    /// One page of the non-cursor historical view. Only requested by an
    /// explicit user backfill; the default sync baseline never walks history.
    pub async fn fetch_history_page(
        &self,
        period: &str,
        offset: usize,
        limit: usize,
    ) -> Result<MagpieFeed, MagpieError> {
        let mut url = Url::parse(&format!("{}/v1/magpie/usage/requests", self.base_url))
            .map_err(|_| MagpieError::new(MagpieErrorCode::InvalidUrl, "invalid Magpie address"))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("period", period);
            query.append_pair("limit", &limit.to_string());
            query.append_pair("offset", &offset.to_string());
        }
        let value = self.get_json(url, false).await?;
        Ok(parse_feed_value(&value))
    }
}

/// Parses a feed page without ever trusting a field's type or size.
pub fn parse_feed(body: &str) -> Result<MagpieFeed, MagpieError> {
    let value: Value = serde_json::from_str(body).map_err(|_| {
        MagpieError::new(
            MagpieErrorCode::MalformedFeed,
            "Magpie feed is not valid JSON",
        )
    })?;
    Ok(parse_feed_value(&value))
}

fn parse_feed_value(value: &Value) -> MagpieFeed {
    let root = value.get("data").unwrap_or(value);
    let mut events = Vec::new();
    if let Some(items) = root
        .get("events")
        .or_else(|| root.get("rows"))
        .and_then(Value::as_array)
    {
        for item in items.iter().take(MAX_EVENTS_PER_PAGE) {
            if let Some(event) = parse_event(item) {
                events.push(event);
            }
        }
    }
    let mut tombstones = Vec::new();
    if let Some(items) = root
        .get("tombstones")
        .or_else(|| root.get("deleted"))
        .and_then(Value::as_array)
    {
        for item in items.iter().take(MAX_EVENTS_PER_PAGE) {
            if let Some(id) = event_id(item) {
                tombstones.push(id);
            }
        }
    }
    let next_cursor = ["nextCursor", "next_cursor", "cursor"]
        .into_iter()
        .find_map(|key| root.get(key).and_then(Value::as_str))
        .map(|cursor| cursor.trim().to_owned())
        .filter(|cursor| !cursor.is_empty() && cursor.chars().count() <= 512);
    let has_more = ["has_more", "hasMore"]
        .into_iter()
        .find_map(|key| root.get(key).and_then(Value::as_bool))
        .unwrap_or(false);
    let total = root.get("total").and_then(Value::as_u64);
    MagpieFeed {
        events,
        tombstones,
        next_cursor,
        has_more,
        total,
    }
}

fn parse_aggregate_value(value: &Value) -> MagpieAggregate {
    let root = value.get("data").unwrap_or(value);
    MagpieAggregate {
        period: text(root, &["period"]),
        since: text(root, &["since"]),
        calls: number(root, &["calls"]),
        errors: number(root, &["errors"]),
        retried: number(root, &["retried"]),
        canceled: number(root, &["canceled"]),
        input_tokens: number(root, &["input", "input_tokens", "inputTokens"]),
        output_tokens: number(root, &["output", "output_tokens", "outputTokens"]),
        cache_read_tokens: number(root, &["cache_read", "cache_read_tokens"]),
        cache_write_tokens: number(root, &["cache_write", "cache_write_tokens"]),
        reasoning_tokens: number(root, &["reasoning", "reasoning_tokens"]),
        cost_estimate: decimal(root, &["cost"]),
        credits: decimal(root, &["credits"]),
        ttft_ms: number(root, &["ttft_ms", "ttftMs"]),
        timed: number(root, &["timed"]),
    }
}

fn parse_event(item: &Value) -> Option<RequestEvent> {
    parse_event_with_fallback(item, None)
}

fn parse_event_with_fallback(item: &Value, fallback_id: Option<String>) -> Option<RequestEvent> {
    let source_event_id = event_id(item)
        .or(fallback_id)
        .or_else(|| derived_event_id(item))?;
    let occurred_at = [
        "occurredAt",
        "occurred_at",
        "timestamp",
        "createdAt",
        "created_at",
        "time",
        "t",
    ]
    .into_iter()
    .find_map(|key| item.get(key))
    .and_then(parse_timestamp)?;
    let priced = item.get("priced").and_then(Value::as_bool);
    Some(RequestEvent {
        source_event_id,
        occurred_at,
        // Provider account labels, key names, sessions and hosts are private
        // identifiers and are deliberately never mapped.
        account_ref: None,
        agent: text(item, &["agent"]),
        provider: text(item, &["provider", "vendor"]),
        model: text(item, &["model", "modelId", "model_id"]),
        requested_model: text(
            item,
            &["requestedModel", "requested_model", "req_name", "req"],
        ),
        served_model: text(item, &["servedModel", "served_model", "served"]),
        input_tokens: number(
            item,
            &[
                "inputTokens",
                "input_tokens",
                "promptTokens",
                "prompt_tokens",
                "in",
            ],
        ),
        output_tokens: number(
            item,
            &[
                "outputTokens",
                "output_tokens",
                "completionTokens",
                "completion_tokens",
                "out",
            ],
        ),
        cache_read_tokens: number(
            item,
            &[
                "cacheReadTokens",
                "cache_read_tokens",
                "cacheRead",
                "cache_read",
            ],
        ),
        cache_write_tokens: number(
            item,
            &[
                "cacheWriteTokens",
                "cache_write_tokens",
                "cacheWrite",
                "cache_write",
            ],
        ),
        reasoning_tokens: number(item, &["reasoningTokens", "reasoning_tokens", "reasoning"]),
        cost_estimate: if priced == Some(false) {
            None
        } else {
            decimal(
                item,
                &[
                    "cost",
                    "costUsd",
                    "cost_usd",
                    "estimatedCost",
                    "estimated_cost",
                ],
            )
        },
        currency: text(item, &["currency"]).map(|value| value.to_ascii_uppercase()),
        latency_ms: number(
            item,
            &["latencyMs", "latency_ms", "durationMs", "duration_ms", "ms"],
        ),
        ttft_ms: number(item, &["ttftMs", "ttft_ms", "ttft"]),
        first_text_ms: number(item, &["firstTextMs", "first_text_ms", "firstText"]),
        retry_count: number(item, &["retryCount", "retry_count", "tries", "retried"]),
        status: status_text(item),
        provenance: text(item, &["ep", "provenance"]).or_else(|| Some(SOURCE_ID.to_owned())),
    })
}

/// Stable synthetic identity for gateway rows that carry no request id (for
/// example failed or internal calls). Built only from whitelisted fields so a
/// re-delivered history page upserts the same row instead of duplicating it.
fn derived_event_id(item: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for key in [
        "t",
        "agent",
        "provider",
        "model",
        "req",
        "req_name",
        "served",
        "in",
        "out",
        "cache_read",
        "cache_write",
        "reasoning",
        "ms",
        "ttft_ms",
        "status",
        "ep",
        "cost",
        "priced",
    ] {
        if let Some(value) = item.get(key).filter(|value| !value.is_null()) {
            parts.push(format!("{key}={value}"));
        }
    }
    (!parts.is_empty()).then(|| {
        format!(
            "derived:{:016x}",
            super::fnv1a64(parts.join("\u{1f}").as_bytes())
        )
    })
}

fn event_id(item: &Value) -> Option<String> {
    if let Some(value) = item.as_str() {
        return bounded(value).map(str::to_owned);
    }
    if let Some(value) = item.as_u64() {
        return Some(value.to_string());
    }
    // `req` is Magpie's model/route label, not a request identity — using it
    // collapsed tens of thousands of requests into a few hundred rows. The
    // trace id is unique per request; `route_id` is the stable fallback.
    [
        "rid",
        "response_id",
        "route_id",
        "id",
        "eventId",
        "event_id",
        "requestId",
        "request_id",
    ]
    .into_iter()
    .find_map(|key| item.get(key))
    .and_then(|value| {
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_u64().map(|number| number.to_string()))
    })
    .and_then(|value| bounded(&value).map(str::to_owned))
}

fn text(item: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
        .and_then(bounded)
        .map(str::to_owned)
}

fn number(item: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        item.get(*key)
            .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
    })
}

fn decimal(item: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        item.get(*key)
            .and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse().ok()))
            .filter(|value| value.is_finite() && *value >= 0.0)
    })
}

fn parse_timestamp(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        DateTime::parse_from_rfc3339(text).ok()?;
        return Some(text.to_owned());
    }
    let number = value.as_u64()?;
    let (seconds, nanos) = if number > 10_000_000_000 {
        let nanos = u32::try_from((number % 1_000) * 1_000_000).ok()?;
        (number / 1_000, nanos)
    } else {
        (number, 0)
    };
    Utc.timestamp_opt(i64::try_from(seconds).ok()?, nanos)
        .single()
        .map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn status_text(item: &Value) -> Option<String> {
    let value = item.get("status")?;
    let text = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|number| number.to_string()))?;
    bounded(&text).map(str::to_owned)
}

/// One scan of Magpie's local JSONL ledger. Events are returned in file order;
/// the cursor points after the last complete line and is persisted as JSON in
/// `request_event_cursors`.
#[derive(Debug, Clone)]
pub struct LedgerScan {
    pub events: Vec<RequestEvent>,
    pub cursor: Option<super::ScanCursor>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

pub fn scan_ledger(path: &Path, cursor: Option<&super::ScanCursor>) -> LedgerScan {
    let mut outcome = super::ScanOutcome {
        source_id: SOURCE_ID.to_owned(),
        scanned_files: 0,
        events: Vec::new(),
        cursors: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    let cursors: Vec<super::ScanCursor> = cursor.cloned().into_iter().collect();
    let mut events = Vec::new();
    super::scan_jsonl_file_capped(
        path,
        &cursors,
        &mut outcome,
        MAX_LEDGER_BYTES,
        |line, offset| {
            if let Ok(value) = serde_json::from_str::<Value>(line)
                && let Some(event) =
                    parse_event_with_fallback(&value, Some(format!("line:{offset}")))
            {
                events.push(event);
            }
        },
    );
    LedgerScan {
        events,
        cursor: outcome.cursors.into_iter().next(),
        skipped: outcome.skipped,
        errors: outcome.errors,
    }
}

fn bounded(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()
        && trimmed.chars().count() <= MAX_FIELD_CHARS
        && !trimmed.chars().any(char::is_control))
    .then_some(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn only_literal_loopback_addresses_are_accepted() {
        assert_eq!(
            validate_base_url("http://127.0.0.1:8787/").expect("loopback"),
            "http://127.0.0.1:8787"
        );
        assert!(validate_base_url("https://[::1]:8787").is_ok());
        assert_eq!(
            validate_base_url("http://localhost:8787").unwrap_err().code,
            MagpieErrorCode::NotLoopback
        );
        assert_eq!(
            validate_base_url("http://192.168.1.9:8787")
                .unwrap_err()
                .code,
            MagpieErrorCode::NotLoopback
        );
        assert_eq!(
            validate_base_url("http://user:secret@127.0.0.1:8787")
                .unwrap_err()
                .code,
            MagpieErrorCode::InvalidUrl
        );
        assert_eq!(
            validate_base_url("http://127.0.0.1:8787?token=x")
                .unwrap_err()
                .code,
            MagpieErrorCode::InvalidUrl
        );
    }

    #[test]
    fn feed_parsing_tolerates_both_field_spellings_and_skips_bad_rows() {
        let feed = parse_feed(
            r#"{
              "data": {
                "events": [
                  {"id":"e1","timestamp":1700000000,"model":"gpt-5","input_tokens":10,"output_tokens":4,"costUsd":0.02,"currency":"usd","status":"ok"},
                  {"eventId":2,"occurredAt":"2026-01-02T03:04:05Z","cacheReadTokens":7},
                  {"model":"missing-id"},
                  {"id":"bad-time","timestamp":"not-a-time"}
                ],
                "tombstones": ["e0", {"id":"e-old"}],
                "nextCursor": "page-2"
              }
            }"#,
        )
        .expect("feed");
        assert_eq!(feed.events.len(), 2);
        assert_eq!(feed.events[0].source_event_id, "e1");
        assert_eq!(feed.events[0].input_tokens, Some(10));
        assert_eq!(feed.events[0].currency.as_deref(), Some("USD"));
        assert_eq!(feed.events[0].occurred_at, "2023-11-14T22:13:20Z");
        assert_eq!(feed.events[1].source_event_id, "2");
        assert_eq!(feed.events[1].cache_read_tokens, Some(7));
        assert_eq!(feed.tombstones, vec!["e0", "e-old"]);
        assert_eq!(feed.next_cursor.as_deref(), Some("page-2"));
    }

    #[test]
    fn a_loopback_mock_serves_identity_usage_and_one_cursor_page() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .expect("timeout");
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).expect("read");
                let request = String::from_utf8_lossy(&buffer[..read]);
                let body = if request.starts_with("GET /api/hello ") {
                    r#"{"name":"magpie","version":"1.0"}"#
                } else if request.starts_with("GET /v1/magpie/usage/requests") {
                    r#"{"rows":[{"t":"2026-01-01T00:00:00Z","rid":"r1","agent":"claude","provider":"openai","model":"gpt-5","req_name":"GPT-5","served":"gpt-5","in":3,"out":2,"cache_read":4,"cache_write":1,"reasoning":1,"ms":100,"ttft_ms":40,"first_reasoning_ms":35,"status":200,"cost":0.01,"priced":true,"providerAccount":"private-label","host":"api.example.test"}],"deleted":["old"],"next_cursor":"c1","has_more":false}"#
                } else if request.starts_with("GET /v1/magpie/usage ") {
                    r#"{"period":"30d","since":"2026-01-01T00:00:00Z","calls":2,"errors":1,"input":10,"output":4,"cache_read":5,"cache_write":0,"reasoning":2,"cost":0.02,"credits":1.5,"ttft_ms":30,"timed":2}"#
                } else {
                    r#"{"error":"not found"}"#
                };
                let status = if body.contains("not found") {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).expect("write");
            }
        });
        tauri::async_runtime::block_on(async {
            let client = MagpieClient::new(&format!("http://{address}")).expect("client");
            client.hello().await.expect("identity");
            let aggregate = client.fetch_usage().await.expect("usage");
            assert_eq!(aggregate.calls, Some(2));
            assert_eq!(aggregate.input_tokens, Some(10));
            assert_eq!(aggregate.reasoning_tokens, Some(2));
            assert_eq!(aggregate.cost_estimate, Some(0.02));
            let feed = client.fetch_feed(None).await.expect("feed");
            assert_eq!(feed.events.len(), 1);
            assert_eq!(feed.tombstones, vec!["old"]);
            assert_eq!(feed.next_cursor.as_deref(), Some("c1"));
            assert!(!feed.has_more);
            let event = &feed.events[0];
            assert_eq!(event.source_event_id, "r1");
            assert_eq!(event.agent.as_deref(), Some("claude"));
            assert_eq!(event.requested_model.as_deref(), Some("GPT-5"));
            assert_eq!(event.served_model.as_deref(), Some("gpt-5"));
            assert_eq!(event.reasoning_tokens, Some(1));
            assert_eq!(event.ttft_ms, Some(40));
            assert_eq!(event.status.as_deref(), Some("200"));
            assert_eq!(event.cost_estimate, Some(0.01));
            // Private account labels and hosts are never mapped.
            assert!(event.account_ref.is_none());
        });
        server.join().expect("server");
    }

    #[test]
    fn rows_without_request_ids_get_a_stable_derived_identity() {
        let body = r#"{"rows":[{"t":"2026-12-15T06:09:14Z","agent":"magpie","provider":"workbuddy-ai","model":"gpt-6-astra","status":400,"ms":1532}],"deleted":[],"next_cursor":"c2","has_more":false}"#;
        let first = parse_feed(body).expect("feed");
        let second = parse_feed(body).expect("feed");
        assert!(first.events[0].source_event_id.starts_with("derived:"));
        assert_eq!(
            first.events[0].source_event_id,
            second.events[0].source_event_id
        );
        assert_eq!(first.events[0].status.as_deref(), Some("400"));
    }

    #[test]
    fn a_rejected_cursor_is_reported_as_feed_reset() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer).expect("read");
            let body = r#"{"error":"expired cursor"}"#;
            let response = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).expect("write");
        });
        tauri::async_runtime::block_on(async {
            let client = MagpieClient::new(&format!("http://{address}")).expect("client");
            let error = client.fetch_feed(Some("stale")).await.expect_err("reset");
            assert_eq!(error.code, MagpieErrorCode::FeedReset);
            assert_eq!(error.code.as_str(), "MAGPIE_FEED_RESET_REQUIRED");
        });
        server.join().expect("server");
    }

    #[test]
    fn the_local_jsonl_ledger_scans_incrementally_with_its_real_fields() {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-magpie-ledger-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("usage.jsonl");
        std::fs::write(
            &path,
            "{\"t\":\"2026-12-15T04:00:00Z\",\"rid\":\"trace_1\",\"provider\":\"anthropic\",\"providerAccount\":\"work\",\"model\":\"claude-sonnet\",\"in\":12,\"out\":3,\"cache_read\":4,\"cache_write\":1,\"ms\":250,\"status\":200}\n",
        )
        .expect("write");
        let first = scan_ledger(&path, None);
        assert_eq!(first.events.len(), 1);
        assert_eq!(first.events[0].source_event_id, "trace_1");
        assert_eq!(first.events[0].input_tokens, Some(12));
        assert_eq!(first.events[0].output_tokens, Some(3));
        assert_eq!(first.events[0].cache_read_tokens, Some(4));
        assert_eq!(first.events[0].latency_ms, Some(250));
        assert_eq!(first.events[0].status.as_deref(), Some("200"));
        assert!(first.events[0].account_ref.is_none());
        let cursor = first.cursor.expect("cursor");

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open")
            .write_all(
                b"{\"t\":\"2026-12-15T04:01:00Z\",\"rid\":\"trace_2\",\"model\":\"gpt-5\",\"in\":1}\n",
            )
            .expect("append");
        let second = scan_ledger(&path, Some(&cursor));
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].source_event_id, "trace_2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn control_characters_and_overlong_fields_are_dropped() {
        let feed = parse_feed(
            r#"{"events":[{"id":"e1","time":"2026-01-02T03:04:05Z","model":"bad\nmodel"}]}"#,
        )
        .expect("feed");
        assert!(feed.events[0].model.is_none());
    }
}
