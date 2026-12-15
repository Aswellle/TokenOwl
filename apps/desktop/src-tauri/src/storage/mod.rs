// SQLite persistence layer
// Original content moved from src-tauri/src/persistence.rs
//! Local `SQLite` persistence for provider configuration, accounts, snapshots, and refresh state.
//!
//! The database deliberately stores normalized data only. Provider response bodies and
//! credential values never cross this module's API or appear in its schema.

use crate::domain::provider::{
    OpenAiCompatibleConfig, QuotaSnapshot, QuotaSnapshotSet, SnapshotStatus,
};
use crate::domain::state::{
    AccountMetadata, Freshness, FreshnessPolicy, RefreshState, RefreshStatus,
};
use crate::usage::LocalUsageEvent;
use crate::usage::magpie::{MagpieAggregate, MagpieFeed};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

mod migrations;

pub use migrations::SCHEMA_VERSION;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite storage error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialized local data is invalid: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("local database schema version {found} is newer than supported version {supported}")]
    UnsupportedSchema { found: i32, supported: i32 },
    #[error("SQLite pragma {name} did not take effect: {value}")]
    Pragma { name: &'static str, value: String },
    #[error("local storage value is invalid: {0}")]
    InvalidData(String),
    #[error("local database failed integrity check: {messages}")]
    Integrity { messages: String },
    #[error("schema migration {version:04} ({name}) failed: {source}")]
    Migration {
        version: i32,
        name: &'static str,
        #[source]
        source: rusqlite::Error,
    },
    #[error("local database backup could not be written: {0}")]
    Backup(#[from] std::io::Error),
}

/// A normalized snapshot together with its local observation time and freshness.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotViewDto {
    pub account_id: String,
    pub snapshot: QuotaSnapshot,
    pub observed_at: u64,
    pub freshness: Freshness,
}

/// Serializable account view for later Tauri command integration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountViewDto {
    pub account: AccountMetadata,
    pub provider: Option<OpenAiCompatibleConfig>,
    pub snapshots: Vec<SnapshotViewDto>,
    pub refresh: RefreshState,
}

/// One stored notification. `kind`/`severity` are the stable string forms of
/// the domain enums so this layer stays independent of the notifications
/// module; the conversion back is owned there.
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationRecord {
    pub id: String,
    pub account_id: Option<String>,
    pub provider_id: Option<String>,
    pub kind: String,
    pub severity: String,
    pub title: String,
    pub message: String,
    pub dedup_key: String,
    pub created_at: u64,
    pub read_at: Option<u64>,
}

/// One recorded usage observation. `unit` is the lowercase string form of
/// `QuotaUnit` (`token`/`currency`/…), kept as text so this layer stays
/// independent of the daily-aggregation policy.
#[derive(Clone, Debug, PartialEq)]
pub struct HistorySample {
    pub account_id: String,
    pub metric_key: String,
    pub observed_at: u64,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub limit: Option<f64>,
    pub unit: String,
    pub currency: Option<String>,
}

/// One aggregated local-usage day/model row. Token classes never merge.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalUsageDayRow {
    pub day_start_unix: i64,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub event_count: i64,
}

/// One aggregated gateway-request day. Separate from local agent usage:
/// these rows come from the optional Magpie ledger only.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestActivityDayRow {
    pub day_start_unix: i64,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
}

/// Optional exact-match filters for the gateway request list and totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestActivityFilter {
    pub agent: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// One stored gateway request, already stripped of private identifiers.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestEventRow {
    pub occurred_at: String,
    pub occurred_at_unix: i64,
    pub agent: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub requested_model: Option<String>,
    pub served_model: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub cost_estimate: Option<f64>,
    pub currency: Option<String>,
    pub latency_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub first_text_ms: Option<i64>,
    pub status: Option<String>,
    pub retry_count: Option<i64>,
    pub provenance: Option<String>,
}

/// Distinct values available for the filter controls in one window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestActivityFacets {
    pub agents: Vec<String>,
    pub providers: Vec<String>,
    pub models: Vec<String>,
}

/// Gateway request totals for one window. Cost stays `None` when the feed
/// mixes currencies or omits prices; it is never estimated.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestActivitySummary {
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_estimate: Option<f64>,
    pub currency: Option<String>,
    pub last_event_at: Option<i64>,
    pub latency_ms_total: i64,
    pub latency_count: i64,
    pub ttft_ms_total: i64,
    pub ttft_count: i64,
    pub days: Vec<RequestActivityDayRow>,
}

/// History observations older than this are pruned whenever new ones land.
///
/// The dashboard's usage heatmap renders 26 weeks (182 days); retention must
/// cover that window plus statistical margin, so it holds a full year. The
/// old 90-day value pruned data the UI still displayed as an always-empty
/// band. Pruning only ever affects the future: data already removed by the
/// old policy cannot be recovered by raising the constant.
pub const HISTORY_RETENTION_SECS: u64 = 365 * 86_400;

/// Synchronous repository. Tauri callers can place it behind `Arc<Mutex<_>>`.
pub struct LocalRepository {
    connection: Connection,
}

impl LocalRepository {
    /// Opens or creates a file-backed database and applies all migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        let connection = Connection::open(path)?;
        Self::from_connection(connection, true, Some(path))
    }

    /// Opens an isolated database for tests or ephemeral sessions.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let connection = Connection::open_in_memory()?;
        Self::from_connection(connection, false, None)
    }

    fn from_connection(
        connection: Connection,
        enable_wal: bool,
        database_path: Option<&Path>,
    ) -> Result<Self, StorageError> {
        connection.pragma_update(None, "foreign_keys", true)?;
        if enable_wal {
            let mode: String =
                connection
                    .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(StorageError::Pragma {
                    name: "journal_mode",
                    value: mode,
                });
            }
        }
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // Refresh waves hold several connections against the same file at
        // once. Without a busy handler a write-lock conflict returns
        // SQLITE_BUSY immediately; waiting here turns that structural
        // transient failure into a short pause instead.
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        migrations::apply_migrations(&connection, database_path)?;
        Ok(Self { connection })
    }

    pub fn schema_version(&self) -> Result<i32, StorageError> {
        Ok(self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    pub fn upsert_provider(
        &self,
        config: &OpenAiCompatibleConfig,
        updated_at: u64,
    ) -> Result<(), StorageError> {
        config
            .validate()
            .map_err(|error| StorageError::InvalidData(error.message))?;
        let config_json = serde_json::to_string(config)?;
        let descriptor_json = serde_json::to_string(&config.descriptor())?;
        self.connection.execute(
            "INSERT INTO providers (id, config_json, descriptor_json, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET config_json = excluded.config_json,
                 descriptor_json = excluded.descriptor_json,
                 updated_at = excluded.updated_at",
            params![
                config.id,
                config_json,
                descriptor_json,
                i64::try_from(updated_at).unwrap_or(0),
            ],
        )?;
        Ok(())
    }

    pub fn provider(
        &self,
        provider_id: &str,
    ) -> Result<Option<OpenAiCompatibleConfig>, StorageError> {
        let serialized = self
            .connection
            .query_row(
                "SELECT config_json FROM providers WHERE id = ?1",
                [provider_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        serialized
            .map(|value| serde_json::from_str(&value).map_err(StorageError::from))
            .transpose()
    }

    pub fn providers(&self) -> Result<Vec<OpenAiCompatibleConfig>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT config_json FROM providers ORDER BY id")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let serialized = rows.collect::<Result<Vec<_>, _>>()?;
        serialized
            .into_iter()
            .map(|value| serde_json::from_str(&value).map_err(StorageError::from))
            .collect()
    }

    pub fn upsert_account(
        &self,
        account: &AccountMetadata,
        updated_at: u64,
    ) -> Result<(), StorageError> {
        let metadata_json = serde_json::to_string(&account.metadata)?;
        self.connection.execute(
            "INSERT INTO accounts
                (id, provider_id, label, account_type, credential_ref, metadata_json, enabled, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id,
                 label = excluded.label,
                 account_type = excluded.account_type,
                 credential_ref = excluded.credential_ref,
                 metadata_json = excluded.metadata_json,
                 enabled = excluded.enabled,
                 updated_at = excluded.updated_at",
            params![
                account.id,
                account.provider_id,
                account.label,
                account.account_type,
                account.credential_ref,
                metadata_json,
                i64::from(account.enabled),
                i64::try_from(updated_at).unwrap_or(0),
            ],
        )?;
        Ok(())
    }

    pub fn account(&self, account_id: &str) -> Result<Option<AccountMetadata>, StorageError> {
        self.connection
            .query_row(
                "SELECT id, provider_id, label, account_type, credential_ref,
                        metadata_json, enabled
                   FROM accounts WHERE id = ?1",
                [account_id],
                |row| {
                    let metadata_json: String = row.get(5)?;
                    let enabled: i64 = row.get(6)?;
                    Ok(AccountMetadata {
                        id: row.get(0)?,
                        provider_id: row.get(1)?,
                        label: row.get(2)?,
                        account_type: row.get(3)?,
                        credential_ref: row.get(4)?,
                        metadata: serde_json::from_str(&metadata_json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                5,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?,
                        enabled: enabled != 0,
                    })
                },
            )
            .optional()
            .map_err(StorageError::from)
    }

    pub fn accounts(&self) -> Result<Vec<AccountMetadata>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, provider_id, label, account_type, credential_ref,
                    metadata_json, enabled
               FROM accounts ORDER BY label, id",
        )?;
        let rows = statement.query_map([], |row| {
            let metadata_json: String = row.get(5)?;
            let enabled: i64 = row.get(6)?;
            Ok(AccountMetadata {
                id: row.get(0)?,
                provider_id: row.get(1)?,
                label: row.get(2)?,
                account_type: row.get(3)?,
                credential_ref: row.get(4)?,
                metadata: serde_json::from_str(&metadata_json).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        5,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
                enabled: enabled != 0,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    /// Deletes the account and, when this was its last referencing account,
    /// the per-account provider record with it. Snapshots, refresh state and
    /// history points follow the account through `ON DELETE CASCADE`; the
    /// provider foreign key only cascades in the opposite direction, so the
    /// row must be removed here — otherwise a deleted account leaves a stale
    /// provider entry behind that no account can ever refresh again.
    pub fn delete_account(&self, account_id: &str) -> Result<(), StorageError> {
        let transaction = self.connection.unchecked_transaction()?;
        let provider_id: Option<String> = transaction
            .query_row(
                "SELECT provider_id FROM accounts WHERE id = ?1",
                [account_id],
                |row| row.get(0),
            )
            .optional()?;
        transaction.execute("DELETE FROM accounts WHERE id = ?1", [account_id])?;
        if let Some(provider_id) = provider_id {
            // Deleting a provider row cascades to its accounts, so a row still
            // referenced by another account must survive this deletion.
            let references: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM accounts WHERE provider_id = ?1",
                [&provider_id],
                |row| row.get(0),
            )?;
            if references == 0 {
                transaction.execute("DELETE FROM providers WHERE id = ?1", [&provider_id])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Persists only normalized snapshots and atomically replaces the prior set.
    /// Trusted snapshots are also recorded as history observations in the same
    /// transaction (idempotent per timestamp), so the usage timeline grows with
    /// every refresh without a separate write path.
    pub fn upsert_snapshot_set(
        &self,
        account_id: &str,
        snapshots: &QuotaSnapshotSet,
        observed_at: u64,
    ) -> Result<(), StorageError> {
        let latest_observed_at = self.connection.query_row(
            "SELECT MAX(observed_at) FROM snapshots WHERE account_id = ?1",
            [account_id],
            |row| {
                let value: Option<i64> = row.get(0)?;
                Ok(value.and_then(|value| u64::try_from(value).ok()))
            },
        )?;
        if latest_observed_at.is_some_and(|latest| observed_at < latest) {
            return Ok(());
        }
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute("DELETE FROM snapshots WHERE account_id = ?1", [account_id])?;
        for (index, snapshot) in snapshots.iter().enumerate() {
            let key = snapshot_key(snapshot, index);
            let snapshot_json = serde_json::to_string(snapshot)?;
            transaction.execute(
                "INSERT INTO snapshots (account_id, snapshot_key, snapshot_json, observed_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    account_id,
                    key,
                    snapshot_json,
                    i64::try_from(observed_at).unwrap_or(0),
                ],
            )?;
            if matches!(
                snapshot.status,
                SnapshotStatus::Available | SnapshotStatus::Partial
            ) {
                let unit = snapshot.unit.as_ref().map_or("unknown".to_owned(), |unit| {
                    format!("{unit:?}").to_lowercase()
                });
                transaction.execute(
                    "INSERT OR IGNORE INTO history_points
                        (account_id, metric_key, observed_at, used, remaining, quota_limit, unit, currency)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        account_id,
                        key,
                        i64::try_from(observed_at).unwrap_or(0),
                        snapshot.used,
                        snapshot.remaining,
                        snapshot.limit,
                        unit,
                        snapshot.currency,
                    ],
                )?;
            }
        }
        transaction.execute(
            "DELETE FROM history_points WHERE observed_at < ?1",
            [i64::try_from(observed_at.saturating_sub(HISTORY_RETENTION_SECS)).unwrap_or(0)],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// History observations inside `[from, to)`, ordered so consecutive points
    /// of one metric are adjacent (the shape the daily aggregator expects).
    pub fn history_samples(&self, from: u64, to: u64) -> Result<Vec<HistorySample>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT account_id, metric_key, observed_at, used, remaining, quota_limit, unit, currency
               FROM history_points
              WHERE observed_at >= ?1 AND observed_at < ?2
              ORDER BY account_id, metric_key, observed_at",
        )?;
        let rows = statement.query_map(
            params![
                i64::try_from(from).unwrap_or(0),
                i64::try_from(to).unwrap_or(0),
            ],
            |row| {
                Ok(HistorySample {
                    account_id: row.get(0)?,
                    metric_key: row.get(1)?,
                    observed_at: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    used: row.get(3)?,
                    remaining: row.get(4)?,
                    limit: row.get(5)?,
                    unit: row.get(6)?,
                    currency: row.get(7)?,
                })
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    pub fn latest_snapshot_views(
        &self,
        account_id: &str,
        now: u64,
        policy: FreshnessPolicy,
    ) -> Result<Vec<SnapshotViewDto>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT snapshot_json, observed_at FROM snapshots
               WHERE account_id = ?1 ORDER BY snapshot_key",
        )?;
        let rows = statement.query_map([account_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?;
        let mut views = Vec::new();
        for row in rows {
            let (serialized, observed_at) = row?;
            let snapshot: QuotaSnapshot = serde_json::from_str(&serialized)?;
            let freshness = policy.classify(observed_at, now);
            if freshness != Freshness::Expired {
                views.push(SnapshotViewDto {
                    account_id: account_id.to_owned(),
                    snapshot,
                    observed_at,
                    freshness,
                });
            }
        }
        Ok(views)
    }

    pub fn refresh_state(&self, account_id: &str) -> Result<RefreshState, StorageError> {
        let serialized = self
            .connection
            .query_row(
                "SELECT state_json FROM refresh_states WHERE account_id = ?1",
                [account_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        serialized
            .map(|value| serde_json::from_str(&value).map_err(StorageError::from))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub fn save_refresh_state(
        &self,
        account_id: &str,
        state: &RefreshState,
        updated_at: u64,
    ) -> Result<(), StorageError> {
        let state_json = serde_json::to_string(state)?;
        self.connection.execute(
            "INSERT INTO refresh_states (account_id, state_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id) DO UPDATE SET state_json = excluded.state_json,
                 updated_at = excluded.updated_at",
            params![
                account_id,
                state_json,
                i64::try_from(updated_at).unwrap_or(0),
            ],
        )?;
        Ok(())
    }

    pub fn mark_refresh_started(
        &self,
        account_id: &str,
        started_at: u64,
    ) -> Result<RefreshState, StorageError> {
        let mut state = self.refresh_state(account_id)?;
        state.status = RefreshStatus::Refreshing;
        state.last_started_at = Some(started_at);
        state.error_code = None;
        self.save_refresh_state(account_id, &state, started_at)?;
        Ok(state)
    }

    pub fn mark_refresh_succeeded(
        &self,
        account_id: &str,
        completed_at: u64,
    ) -> Result<RefreshState, StorageError> {
        let mut state = self.refresh_state(account_id)?;
        state.status = RefreshStatus::Succeeded;
        state.consecutive_failures = 0;
        state.last_completed_at = Some(completed_at);
        state.next_attempt_at = None;
        state.last_success_at = Some(completed_at);
        // A success also clears the failure attribution: the diagnostic
        // fields describe the most recent attempt.
        state.http_status = None;
        state.endpoint_kind = None;
        // `last_error_code` deliberately survives: the notification pipeline
        // reads it to announce a recovery exactly once, then clears it through
        // `clear_recovered_error`. Clearing here would make the transition
        // indistinguishable from an account that was never broken.
        state.error_code = None;
        self.save_refresh_state(account_id, &state, completed_at)?;
        Ok(state)
    }

    /// Drops the retained error code after a recovery notice has been raised,
    /// so the same recovery does not announce itself on every later refresh.
    pub fn clear_recovered_error(&self, account_id: &str, now: u64) -> Result<(), StorageError> {
        let mut state = self.refresh_state(account_id)?;
        if state.last_error_code.is_none() {
            return Ok(());
        }
        state.last_error_code = None;
        self.save_refresh_state(account_id, &state, now)
    }

    pub fn mark_refresh_failed(
        &self,
        account_id: &str,
        failed_at: u64,
        error_code: impl Into<String>,
        next_attempt_at: Option<u64>,
        http_status: Option<u16>,
        endpoint_kind: Option<String>,
    ) -> Result<RefreshState, StorageError> {
        let mut state = self.refresh_state(account_id)?;
        state.status = RefreshStatus::Failed;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        state.last_completed_at = Some(failed_at);
        state.next_attempt_at = next_attempt_at;
        let code = error_code.into();
        // Retained past the next success so a recovery notice knows what it
        // recovered from.
        state.last_error_code = Some(code.clone());
        state.error_code = Some(code);
        state.http_status = http_status;
        state.endpoint_kind = endpoint_kind;
        self.save_refresh_state(account_id, &state, failed_at)?;
        Ok(state)
    }

    pub fn account_view(
        &self,
        account_id: &str,
        now: u64,
        policy: FreshnessPolicy,
    ) -> Result<Option<AccountViewDto>, StorageError> {
        let Some(account) = self.account(account_id)? else {
            return Ok(None);
        };
        let provider = self.provider(&account.provider_id)?;
        let snapshots = self.latest_snapshot_views(account_id, now, policy)?;
        let refresh = self.refresh_state(account_id)?;
        Ok(Some(AccountViewDto {
            account,
            provider,
            snapshots,
            refresh,
        }))
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>, StorageError> {
        let conn = &self.connection;
        let result = conn.query_row(
            "SELECT value_json FROM settings WHERE key = ?1",
            [key],
            |row| row.get::<_, String>(0),
        );
        match result {
            Ok(json) => Ok(Some(serde_json::from_str(&json)?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<(), StorageError> {
        let conn = &self.connection;
        let json = serde_json::to_string(value)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![key, json, i64::try_from(now).unwrap_or(0),],
        )?;
        Ok(())
    }

    /// Inserts a notification unless the same `dedup_key` was already recorded
    /// within `cooldown_secs`. Returns `true` when the row was written, i.e.
    /// the caller may raise the banner. The cooldown check and the insert run
    /// in one transaction, so two racing writers cannot both pass the check
    /// and double-raise.
    pub fn insert_notification(
        &self,
        record: NotificationRecord,
        cooldown_secs: u64,
        now: u64,
    ) -> Result<bool, StorageError> {
        let cooldown_start = now.saturating_sub(cooldown_secs);
        let transaction = self.connection.unchecked_transaction()?;
        let recent: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM notifications WHERE dedup_key = ?1 AND created_at > ?2",
            params![record.dedup_key, i64::try_from(cooldown_start).unwrap_or(0),],
            |row| row.get(0),
        )?;
        if recent > 0 {
            return Ok(false);
        }
        transaction.execute(
            "INSERT INTO notifications
                (id, account_id, provider_id, kind, severity, title, message, dedup_key, created_at, read_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                record.id,
                record.account_id,
                record.provider_id,
                record.kind,
                record.severity,
                record.title,
                record.message,
                record.dedup_key,
                i64::try_from(record.created_at).unwrap_or(0),
                record.read_at.map(|v| i64::try_from(v).unwrap_or(0)),
            ],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Most recent notifications, newest first.
    pub fn notifications(&self, limit: u32) -> Result<Vec<NotificationRecord>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, account_id, provider_id, kind, severity, title, message, dedup_key, created_at, read_at
               FROM notifications ORDER BY created_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([i64::from(limit.max(1))], |row| {
            Ok(NotificationRecord {
                id: row.get(0)?,
                account_id: row.get(1)?,
                provider_id: row.get(2)?,
                kind: row.get(3)?,
                severity: row.get(4)?,
                title: row.get(5)?,
                message: row.get(6)?,
                dedup_key: row.get(7)?,
                created_at: u64::try_from(row.get::<_, i64>(8)?).unwrap_or(0),
                read_at: row
                    .get::<_, Option<i64>>(9)?
                    .and_then(|v| u64::try_from(v).ok()),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    /// Marks the given notifications read; unknown ids are ignored.
    pub fn mark_notifications_read(&self, ids: &[&str], now: u64) -> Result<usize, StorageError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = ids
            .iter()
            .enumerate()
            .map(|(index, _)| format!("?{}", index + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE notifications SET read_at = ?1 WHERE read_at IS NULL AND id IN ({placeholders})"
        );
        let now_param = i64::try_from(now).unwrap_or(0);
        let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![&now_param];
        parameters.extend(ids.iter().map(|id| id as &dyn rusqlite::ToSql));
        Ok(self.connection.execute(&sql, parameters.as_slice())?)
    }

    /// Marks every unread notification read; returns how many changed.
    pub fn mark_all_notifications_read(&self, now: u64) -> Result<usize, StorageError> {
        Ok(self.connection.execute(
            "UPDATE notifications SET read_at = ?1 WHERE read_at IS NULL",
            [i64::try_from(now).unwrap_or(0)],
        )?)
    }

    /// Inserts new local usage events; returns how many were actually new.
    /// The (`source_id`, `source_event_id`) unique pair makes re-scans
    /// idempotent — duplicates are ignored, never updated or duplicated.
    /// The unix copy of `occurred_at` is computed here so the scanner cannot
    /// store an unparsable timestamp silently.
    pub fn insert_local_usage_events(
        &self,
        source_id: &str,
        events: &[LocalUsageEvent],
        scanned_at: u64,
    ) -> Result<usize, StorageError> {
        let mut inserted = 0usize;
        let transaction = self.connection.unchecked_transaction()?;
        for event in events {
            let occurred_at_unix = chrono::DateTime::parse_from_rfc3339(&event.occurred_at)
                .map_err(|_| {
                    StorageError::InvalidData(
                        "local usage event carries a non-RFC3339 timestamp".to_owned(),
                    )
                })?
                .timestamp();
            let changed = transaction.execute(
                "INSERT OR IGNORE INTO local_usage_events
                    (source_id, source_event_id, occurred_at, occurred_at_unix,
                     session_id, model, project_ref, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, cost_estimate, scanned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    source_id,
                    event.source_event_id,
                    event.occurred_at,
                    occurred_at_unix,
                    event.session_id,
                    event.model,
                    event.project_ref,
                    event.input_tokens.and_then(|v| i64::try_from(v).ok()),
                    event.output_tokens.and_then(|v| i64::try_from(v).ok()),
                    event.cache_read_tokens.and_then(|v| i64::try_from(v).ok()),
                    event.cache_write_tokens.and_then(|v| i64::try_from(v).ok()),
                    event.cost_estimate,
                    i64::try_from(scanned_at).unwrap_or(0),
                ],
            )?;
            inserted += changed;
        }
        transaction.commit()?;
        Ok(inserted)
    }

    /// Per-day, per-model totals of local usage inside `[from, to)` (unix
    /// seconds). Different token classes stay separate; cost is always
    /// unknown because no price table ships with the app.
    pub fn local_usage_daily(
        &self,
        from: u64,
        to: u64,
    ) -> Result<Vec<LocalUsageDayRow>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT occurred_at_unix / 86400 * 86400 AS day_bucket,
                    COALESCE(model, 'unknown') AS model,
                    SUM(COALESCE(input_tokens, 0)),
                    SUM(COALESCE(output_tokens, 0)),
                    SUM(COALESCE(cache_read_tokens, 0)),
                    SUM(COALESCE(cache_write_tokens, 0)),
                    COUNT(*)
               FROM local_usage_events
              WHERE occurred_at_unix >= ?1 AND occurred_at_unix < ?2
              GROUP BY day_bucket, model
              ORDER BY day_bucket DESC, model",
        )?;
        let rows = statement.query_map(
            params![
                i64::try_from(from).unwrap_or(0),
                i64::try_from(to).unwrap_or(0),
            ],
            |row| {
                Ok(LocalUsageDayRow {
                    day_start_unix: row.get(0)?,
                    model: row.get(1)?,
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_write_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    event_count: row.get(6)?,
                })
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    /// Number of stored local usage events per source, for the source
    /// status card.
    pub fn local_usage_counts(&self) -> Result<Vec<(String, i64)>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT source_id, COUNT(*) FROM local_usage_events GROUP BY source_id ORDER BY source_id",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    /// Removes every local usage event — the explicit "delete this source's
    /// data" action behind the opt-in toggle.
    pub fn clear_local_usage_events(&self, source_id: Option<&str>) -> Result<usize, StorageError> {
        let changed = match source_id {
            Some(source) => self.connection.execute(
                "DELETE FROM local_usage_events WHERE source_id = ?1",
                [source],
            )?,
            None => self
                .connection
                .execute("DELETE FROM local_usage_events", [])?,
        };
        Ok(changed)
    }

    /// The last successfully applied gateway cursor, if any.
    pub fn request_event_cursor(&self, source_id: &str) -> Result<Option<String>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT cursor FROM request_event_cursors WHERE source_id = ?1")?;
        let mut rows = statement.query([source_id])?;
        Ok(rows
            .next()?
            .map(|row| row.get::<_, String>(0))
            .transpose()?)
    }

    /// Applies one gateway page atomically: events upserted, tombstones marked
    /// deleted, and the next cursor stored in the same transaction. A failed
    /// page leaves the previous cursor and data untouched.
    pub fn apply_request_feed(
        &self,
        source_id: &str,
        feed: &MagpieFeed,
        synced_at: u64,
    ) -> Result<usize, StorageError> {
        let updated_at = i64::try_from(synced_at).unwrap_or(0);
        let transaction = self.connection.unchecked_transaction()?;
        for event in &feed.events {
            let occurred_at_unix = chrono::DateTime::parse_from_rfc3339(&event.occurred_at)
                .map_err(|_| {
                    StorageError::InvalidData(
                        "Magpie event carries a non-RFC3339 timestamp".to_owned(),
                    )
                })?
                .timestamp();
            transaction.execute(
                "INSERT INTO request_events
                    (source_id, source_event_id, occurred_at, occurred_at_unix,
                     account_ref, agent, provider, model, requested_model, served_model,
                     input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                     reasoning_tokens, cost_estimate, currency, latency_ms, ttft_ms,
                     first_text_ms, retry_count, status, provenance, deleted, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                         ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, 0, ?24)
                 ON CONFLICT(source_id, source_event_id) DO UPDATE SET
                    occurred_at = excluded.occurred_at,
                    occurred_at_unix = excluded.occurred_at_unix,
                    account_ref = excluded.account_ref,
                    agent = excluded.agent,
                    provider = excluded.provider,
                    model = excluded.model,
                    requested_model = excluded.requested_model,
                    served_model = excluded.served_model,
                    input_tokens = excluded.input_tokens,
                    output_tokens = excluded.output_tokens,
                    cache_read_tokens = excluded.cache_read_tokens,
                    cache_write_tokens = excluded.cache_write_tokens,
                    reasoning_tokens = excluded.reasoning_tokens,
                    cost_estimate = excluded.cost_estimate,
                    currency = excluded.currency,
                    latency_ms = excluded.latency_ms,
                    ttft_ms = excluded.ttft_ms,
                    first_text_ms = excluded.first_text_ms,
                    retry_count = excluded.retry_count,
                    status = excluded.status,
                    provenance = excluded.provenance,
                    deleted = 0,
                    updated_at = excluded.updated_at",
                params![
                    source_id,
                    event.source_event_id,
                    event.occurred_at,
                    occurred_at_unix,
                    event.account_ref,
                    event.agent,
                    event.provider,
                    event.model,
                    event.requested_model,
                    event.served_model,
                    opt_i64(event.input_tokens),
                    opt_i64(event.output_tokens),
                    opt_i64(event.cache_read_tokens),
                    opt_i64(event.cache_write_tokens),
                    opt_i64(event.reasoning_tokens),
                    event.cost_estimate,
                    event.currency,
                    opt_i64(event.latency_ms),
                    opt_i64(event.ttft_ms),
                    opt_i64(event.first_text_ms),
                    opt_i64(event.retry_count),
                    event.status,
                    event.provenance,
                    updated_at,
                ],
            )?;
        }
        for tombstone in &feed.tombstones {
            transaction.execute(
                "UPDATE request_events SET deleted = 1, updated_at = ?1
                  WHERE source_id = ?2 AND source_event_id = ?3",
                params![updated_at, source_id, tombstone],
            )?;
        }
        if let Some(cursor) = feed
            .next_cursor
            .as_deref()
            .filter(|cursor| !cursor.is_empty())
        {
            transaction.execute(
                "INSERT INTO request_event_cursors (source_id, cursor, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(source_id) DO UPDATE SET
                    cursor = excluded.cursor, updated_at = excluded.updated_at",
                params![source_id, cursor, updated_at],
            )?;
        }
        transaction.commit()?;
        Ok(feed.events.len())
    }

    /// Stores the aggregate snapshot from `/v1/magpie/usage`. One row per
    /// source and period; every counter stays nullable.
    pub fn save_request_aggregate(
        &self,
        source_id: &str,
        period: &str,
        aggregate: &MagpieAggregate,
        fetched_at: u64,
    ) -> Result<(), StorageError> {
        self.connection.execute(
            "INSERT INTO request_activity_aggregates
                (source_id, period, since, fetched_at, calls, errors, retried, canceled,
                 input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                 reasoning_tokens, cost_estimate, credits, ttft_ms, timed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(source_id, period) DO UPDATE SET
                since = excluded.since,
                fetched_at = excluded.fetched_at,
                calls = excluded.calls,
                errors = excluded.errors,
                retried = excluded.retried,
                canceled = excluded.canceled,
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                reasoning_tokens = excluded.reasoning_tokens,
                cost_estimate = excluded.cost_estimate,
                credits = excluded.credits,
                ttft_ms = excluded.ttft_ms,
                timed = excluded.timed",
            params![
                source_id,
                period,
                aggregate.since,
                i64::try_from(fetched_at).unwrap_or(0),
                opt_i64(aggregate.calls),
                opt_i64(aggregate.errors),
                opt_i64(aggregate.retried),
                opt_i64(aggregate.canceled),
                opt_i64(aggregate.input_tokens),
                opt_i64(aggregate.output_tokens),
                opt_i64(aggregate.cache_read_tokens),
                opt_i64(aggregate.cache_write_tokens),
                opt_i64(aggregate.reasoning_tokens),
                aggregate.cost_estimate,
                aggregate.credits,
                opt_i64(aggregate.ttft_ms),
                opt_i64(aggregate.timed),
            ],
        )?;
        Ok(())
    }

    /// Reads the last aggregate snapshot for a source and period.
    pub fn request_aggregate(
        &self,
        source_id: &str,
        period: &str,
    ) -> Result<Option<(MagpieAggregate, u64)>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT since, fetched_at, calls, errors, retried, canceled, input_tokens,
                    output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    cost_estimate, credits, ttft_ms, timed
               FROM request_activity_aggregates
              WHERE source_id = ?1 AND period = ?2",
        )?;
        let mut rows = statement.query(params![source_id, period])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let aggregate = MagpieAggregate {
            period: Some(period.to_owned()),
            since: row.get(0)?,
            calls: opt_u64(row.get(2)?),
            errors: opt_u64(row.get(3)?),
            retried: opt_u64(row.get(4)?),
            canceled: opt_u64(row.get(5)?),
            input_tokens: opt_u64(row.get(6)?),
            output_tokens: opt_u64(row.get(7)?),
            cache_read_tokens: opt_u64(row.get(8)?),
            cache_write_tokens: opt_u64(row.get(9)?),
            reasoning_tokens: opt_u64(row.get(10)?),
            cost_estimate: row.get(11)?,
            credits: row.get(12)?,
            ttft_ms: opt_u64(row.get(13)?),
            timed: opt_u64(row.get(14)?),
        };
        Ok(Some((
            aggregate,
            u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
        )))
    }

    /// Token totals and daily buckets for the gateway ledger. Rows from
    /// different sources never mix: the caller must ask for one `source_id`.
    pub fn request_activity_summary(
        &self,
        source_id: &str,
        from: u64,
        to: u64,
    ) -> Result<RequestActivitySummary, StorageError> {
        self.request_activity_summary_filtered(
            source_id,
            from,
            to,
            &RequestActivityFilter::default(),
        )
    }

    /// Filtered totals and daily buckets. A partial cost column or mixed
    /// currency cannot form a total; leaving it unknown is honest.
    #[allow(clippy::too_many_lines)]
    pub fn request_activity_summary_filtered(
        &self,
        source_id: &str,
        from: u64,
        to: u64,
        filter: &RequestActivityFilter,
    ) -> Result<RequestActivitySummary, StorageError> {
        let from_param = i64::try_from(from).unwrap_or(0);
        let to_param = i64::try_from(to).unwrap_or(0);
        let (clause, filter_values) = request_filter_clause(filter, 4);
        let mut values: Vec<rusqlite::types::Value> = vec![
            source_id.to_owned().into(),
            from_param.into(),
            to_param.into(),
        ];
        values.extend(filter_values.into_iter().map(rusqlite::types::Value::Text));
        let sql = format!(
            "SELECT COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_write_tokens), 0),
                    COALESCE(SUM(reasoning_tokens), 0),
                    SUM(cost_estimate),
                    COUNT(cost_estimate),
                    COUNT(DISTINCT currency),
                    MIN(currency),
                    MAX(occurred_at_unix),
                    COALESCE(SUM(latency_ms), 0),
                    COUNT(latency_ms),
                    COALESCE(SUM(ttft_ms), 0),
                    COUNT(ttft_ms)
               FROM request_events
              WHERE source_id = ?1 AND deleted = 0
                AND occurred_at_unix >= ?2 AND occurred_at_unix < ?3{clause}"
        );
        let (
            request_count,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_sum,
            cost_count,
            currency_count,
            currency,
            last_event_at,
            latency_ms_total,
            latency_count,
            ttft_ms_total,
            ttft_count,
        ) = self
            .connection
            .query_row(&sql, rusqlite::params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Option<f64>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<i64>>(10)?,
                    row.get::<_, i64>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, i64>(13)?,
                    row.get::<_, i64>(14)?,
                ))
            })?;
        let day_sql = format!(
            "SELECT occurred_at_unix / 86400 * 86400 AS day_bucket,
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_write_tokens), 0),
                    COALESCE(SUM(reasoning_tokens), 0)
               FROM request_events
              WHERE source_id = ?1 AND deleted = 0
                AND occurred_at_unix >= ?2 AND occurred_at_unix < ?3{clause}
              GROUP BY day_bucket
              ORDER BY day_bucket DESC"
        );
        let mut statement = self.connection.prepare(&day_sql)?;
        let days = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok(RequestActivityDayRow {
                    day_start_unix: row.get(0)?,
                    request_count: row.get(1)?,
                    input_tokens: row.get(2)?,
                    output_tokens: row.get(3)?,
                    cache_read_tokens: row.get(4)?,
                    cache_write_tokens: row.get(5)?,
                    reasoning_tokens: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(RequestActivitySummary {
            request_count,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_estimate: (cost_count == request_count && currency_count <= 1)
                .then_some(cost_sum)
                .flatten(),
            currency: (currency_count == 1).then_some(currency).flatten(),
            last_event_at,
            latency_ms_total,
            latency_count,
            ttft_ms_total,
            ttft_count,
            days,
        })
    }

    /// One page of stored requests, newest first, with optional exact filters.
    pub fn request_activity_events_filtered(
        &self,
        source_id: &str,
        from: u64,
        to: u64,
        filter: &RequestActivityFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RequestEventRow>, StorageError> {
        let from_param = i64::try_from(from).unwrap_or(0);
        let to_param = i64::try_from(to).unwrap_or(0);
        let (clause, filter_values) = request_filter_clause(filter, 4);
        let limit_index = 4 + filter_values.len();
        let offset_index = limit_index + 1;
        let sql = format!(
            "SELECT occurred_at, occurred_at_unix, agent, provider, model, requested_model,
                    served_model, input_tokens, output_tokens, cache_read_tokens,
                    cache_write_tokens, reasoning_tokens, cost_estimate, currency,
                    latency_ms, ttft_ms, first_text_ms, status, retry_count, provenance
               FROM request_events
              WHERE source_id = ?1 AND deleted = 0
                AND occurred_at_unix >= ?2 AND occurred_at_unix < ?3{clause}
              ORDER BY occurred_at_unix DESC, id DESC
              LIMIT ?{limit_index} OFFSET ?{offset_index}"
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            source_id.to_owned().into(),
            from_param.into(),
            to_param.into(),
        ];
        values.extend(filter_values.into_iter().map(rusqlite::types::Value::Text));
        values.push(limit.clamp(1, 500).into());
        values.push(offset.max(0).into());
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok(RequestEventRow {
                    occurred_at: row.get(0)?,
                    occurred_at_unix: row.get(1)?,
                    agent: row.get(2)?,
                    provider: row.get(3)?,
                    model: row.get(4)?,
                    requested_model: row.get(5)?,
                    served_model: row.get(6)?,
                    input_tokens: row.get(7)?,
                    output_tokens: row.get(8)?,
                    cache_read_tokens: row.get(9)?,
                    cache_write_tokens: row.get(10)?,
                    reasoning_tokens: row.get(11)?,
                    cost_estimate: row.get(12)?,
                    currency: row.get(13)?,
                    latency_ms: row.get(14)?,
                    ttft_ms: row.get(15)?,
                    first_text_ms: row.get(16)?,
                    status: row.get(17)?,
                    retry_count: row.get(18)?,
                    provenance: row.get(19)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Distinct agent/provider/model values in a window for filter controls.
    pub fn request_activity_facets(
        &self,
        source_id: &str,
        from: u64,
        to: u64,
    ) -> Result<RequestActivityFacets, StorageError> {
        let from_param = i64::try_from(from).unwrap_or(0);
        let to_param = i64::try_from(to).unwrap_or(0);
        let collect = |column: &str| -> Result<Vec<String>, StorageError> {
            let sql = format!(
                "SELECT DISTINCT {column} FROM request_events
                  WHERE source_id = ?1 AND deleted = 0
                    AND occurred_at_unix >= ?2 AND occurred_at_unix < ?3
                    AND {column} IS NOT NULL AND {column} <> ''
                  ORDER BY {column} LIMIT 100"
            );
            let mut statement = self.connection.prepare(&sql)?;
            let rows = statement
                .query_map(params![source_id, from_param, to_param], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(rows)
        };
        Ok(RequestActivityFacets {
            agents: collect("agent")?,
            providers: collect("provider")?,
            models: collect("model")?,
        })
    }

    /// Removes the gateway ledger and its cursor for one source. The next
    /// sync starts from the beginning of the feed/file.
    pub fn clear_request_events(&self, source_id: &str) -> Result<usize, StorageError> {
        let transaction = self.connection.unchecked_transaction()?;
        let changed = transaction.execute(
            "DELETE FROM request_events WHERE source_id = ?1",
            [source_id],
        )?;
        transaction.execute(
            "DELETE FROM request_event_cursors WHERE source_id = ?1",
            [source_id],
        )?;
        transaction.execute(
            "DELETE FROM request_activity_aggregates WHERE source_id = ?1",
            [source_id],
        )?;
        transaction.commit()?;
        Ok(changed)
    }

    /// Bounds gateway-ledger growth: drops rows older than `retention_secs`,
    /// then keeps at most `max_rows` newest (by event time).
    pub fn prune_request_events(
        &self,
        now: u64,
        retention_secs: u64,
        max_rows: i64,
    ) -> Result<usize, StorageError> {
        let cutoff = now.saturating_sub(retention_secs);
        let transaction = self.connection.unchecked_transaction()?;
        let mut removed = transaction.execute(
            "DELETE FROM request_events WHERE occurred_at_unix < ?1",
            [i64::try_from(cutoff).unwrap_or(0)],
        )?;
        removed += transaction.execute(
            "DELETE FROM request_events WHERE id NOT IN (
                 SELECT id FROM request_events ORDER BY occurred_at_unix DESC, id DESC LIMIT ?1
             )",
            [max_rows.max(0)],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    /// Bounds history growth: drops rows older than `retention_secs`, then
    /// keeps at most `max_rows` newest.
    pub fn prune_notifications(
        &self,
        now: u64,
        retention_secs: u64,
        max_rows: i64,
    ) -> Result<(), StorageError> {
        let cutoff = now.saturating_sub(retention_secs);
        self.connection.execute(
            "DELETE FROM notifications WHERE created_at < ?1",
            [i64::try_from(cutoff).unwrap_or(0)],
        )?;
        self.connection.execute(
            "DELETE FROM notifications WHERE id NOT IN (
                 SELECT id FROM notifications ORDER BY created_at DESC, rowid DESC LIMIT ?1
             )",
            [max_rows],
        )?;
        Ok(())
    }
}

fn snapshot_key(snapshot: &QuotaSnapshot, index: usize) -> String {
    let base = snapshot
        .id
        .as_deref()
        .or(snapshot.metric_id.as_deref())
        .or(snapshot.metric_name.as_deref())
        .map_or_else(|| format!("snapshot-{index}"), ToOwned::to_owned);
    let suffix = snapshot
        .unit
        .as_ref()
        .map_or_else(|| index.to_string(), |u| format!("{index}-{u:?}"));
    format!("{base}-{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::{Confidence, DataSource, QuotaUnit, SnapshotStatus};
    use std::collections::HashMap;
    use std::time::Duration;

    fn policy() -> FreshnessPolicy {
        FreshnessPolicy {
            fresh_for: Duration::from_secs(60),
            stale_after: Duration::from_secs(300),
            hard_expire_after: Duration::from_secs(600),
        }
    }

    fn config() -> OpenAiCompatibleConfig {
        OpenAiCompatibleConfig::new("generic", "Generic", "https://provider.test/v1")
    }

    fn account() -> AccountMetadata {
        AccountMetadata::from_auth_input(
            "account-1",
            "generic",
            "Test account",
            "api_key",
            Some("credential-ref-1".to_owned()),
            HashMap::from([
                ("region".to_owned(), "test".to_owned()),
                ("api_key".to_owned(), "must-not-persist".to_owned()),
            ]),
            true,
            Some("must-not-persist"),
        )
    }

    fn snapshot() -> QuotaSnapshot {
        QuotaSnapshot {
            id: Some("quota".to_owned()),
            account_id: Some("account-1".to_owned()),
            metric_id: Some("tokens".to_owned()),
            metric_name: Some("Tokens".to_owned()),
            unit: Some(QuotaUnit::Token),
            used: Some(10.0),
            limit: Some(100.0),
            remaining: Some(90.0),
            source: DataSource::CustomEndpoint,
            confidence: Confidence::Exact,
            status: SnapshotStatus::Available,
            ..QuotaSnapshot::default()
        }
    }

    #[test]
    fn migration_enables_foreign_keys_and_schema_version() {
        let repository = LocalRepository::open_in_memory().expect("database");
        assert_eq!(
            repository.schema_version().expect("version"),
            SCHEMA_VERSION
        );
        repository
            .upsert_account(&account(), 1)
            .expect_err("foreign key should reject an unknown provider");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
    }

    #[test]
    fn secrets_are_absent_from_serialized_account_and_database() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        let account_json =
            serde_json::to_string(&repository.account("account-1").expect("read")).expect("json");
        assert!(!account_json.contains("must-not-persist"));
        let mut statement = repository
            .connection
            .prepare("SELECT metadata_json FROM accounts")
            .expect("query");
        let stored: String = statement.query_row([], |row| row.get(0)).expect("stored");
        assert!(!stored.contains("must-not-persist"));
    }

    #[test]
    fn snapshots_are_monotonic_and_expire_at_hard_boundary() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), 100)
            .expect("snapshot");
        let mut older = snapshot();
        older.used = Some(1.0);
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![older]), 99)
            .expect("older snapshot ignored");
        let views = repository
            .latest_snapshot_views("account-1", 100 + 60, policy())
            .expect("freshness");
        assert_eq!(views[0].snapshot.used, Some(10.0));
        assert_eq!(views[0].freshness, Freshness::Stale);
        let expired = repository
            .latest_snapshot_views("account-1", 700, policy())
            .expect("expiry");
        assert_eq!(expired, Vec::<SnapshotViewDto>::new());
    }

    #[test]
    fn newer_empty_snapshot_sets_clear_previous_values() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), 100)
            .expect("snapshot");
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::default(), 101)
            .expect("empty snapshot set");
        let cleared = repository
            .latest_snapshot_views("account-1", 101, policy())
            .expect("views");
        assert_eq!(cleared, Vec::<SnapshotViewDto>::new());
    }

    fn notification_record(id: &str, dedup_key: &str, created_at: u64) -> NotificationRecord {
        NotificationRecord {
            id: id.to_owned(),
            account_id: Some("account-1".to_owned()),
            provider_id: Some("generic".to_owned()),
            kind: "low_quota".to_owned(),
            severity: "WARNING".to_owned(),
            title: "额度紧张".to_owned(),
            message: "仅剩 5%。".to_owned(),
            dedup_key: dedup_key.to_owned(),
            created_at,
            read_at: None,
        }
    }

    /// Notifications carry foreign keys, so standalone inserts need the
    /// referenced provider and account to exist — same as the live enqueue path.
    fn seed_account(repository: &LocalRepository) {
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
    }

    #[test]
    fn notifications_dedup_within_cooldown_and_repeat_afterwards() {
        let repository = LocalRepository::open_in_memory().expect("database");
        seed_account(&repository);
        let first = repository
            .insert_notification(
                notification_record("n1", "low-quota:a1", 1_000),
                86_400,
                1_000,
            )
            .expect("insert");
        assert!(first, "first occurrence must be stored");
        let suppressed = repository
            .insert_notification(
                notification_record("n2", "low-quota:a1", 2_000),
                86_400,
                2_000,
            )
            .expect("insert");
        assert!(!suppressed, "cooldown must suppress the repeat");
        let later = repository
            .insert_notification(
                notification_record("n3", "low-quota:a1", 1_000 + 86_400 + 1),
                86_400,
                1_000 + 86_400 + 1,
            )
            .expect("insert");
        assert!(later, "after the cooldown the condition may fire again");
    }

    #[test]
    fn notifications_list_is_newest_first_and_mark_read_only_touches_unread() {
        let repository = LocalRepository::open_in_memory().expect("database");
        seed_account(&repository);
        for index in 0..3_u64 {
            repository
                .insert_notification(
                    notification_record(&format!("n{index}"), &format!("k{index}"), 1_000 + index),
                    86_400,
                    1_000 + index,
                )
                .expect("insert");
        }
        let listed = repository.notifications(2).expect("list");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "n2", "newest first");

        let changed = repository
            .mark_notifications_read(&["n1", "unknown"], 5_000)
            .expect("mark");
        assert_eq!(changed, 1, "unknown ids are ignored");
        let changed = repository
            .mark_notifications_read(&["n1"], 5_001)
            .expect("mark");
        assert_eq!(changed, 0, "already-read rows stay untouched");
        let all = repository
            .mark_all_notifications_read(5_002)
            .expect("mark all");
        assert_eq!(all, 2, "only the still-unread rows change");
        let listed = repository.notifications(10).expect("list");
        assert!(listed.iter().all(|record| record.read_at.is_some()));
        assert_eq!(
            listed
                .iter()
                .find(|record| record.id == "n1")
                .and_then(|record| record.read_at),
            Some(5_000),
            "earlier read timestamp is preserved"
        );
    }

    #[test]
    fn notifications_prune_by_age_and_cap() {
        let repository = LocalRepository::open_in_memory().expect("database");
        seed_account(&repository);
        let now = 5_000_000_u64;
        for index in 0..10_u64 {
            let created_at = now - (9 - index) * 100;
            repository
                .insert_notification(
                    notification_record(&format!("n{index}"), &format!("k{index}"), created_at),
                    0,
                    created_at,
                )
                .expect("insert");
        }
        // Everything is recent relative to now, so only the cap can drop rows.
        repository
            .prune_notifications(now, 30 * 86_400, 100)
            .expect("prune");
        assert_eq!(repository.notifications(100).expect("list").len(), 10);
        // Cap keeps the newest rows only.
        repository
            .prune_notifications(now, 30 * 86_400, 4)
            .expect("prune");
        let remaining = repository.notifications(100).expect("list");
        assert_eq!(remaining.len(), 4);
        assert_eq!(remaining[0].id, "n9");
    }

    #[test]
    fn notifications_survive_account_deletion_with_cleared_link() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository
            .insert_notification(
                notification_record("n1", "low-quota:account-1", 1_000),
                0,
                1_000,
            )
            .expect("insert");
        repository.delete_account("account-1").expect("delete");
        let remaining = repository.notifications(10).expect("list");
        assert_eq!(remaining.len(), 1, "history is kept");
        assert_eq!(
            remaining[0].account_id, None,
            "link cleared by ON DELETE SET NULL"
        );
    }

    #[test]
    fn history_records_trusted_snapshots_idempotently_and_respects_monotonic_guard() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), 1_000)
            .expect("first record");
        // Same observation again is idempotent; an older set is ignored.
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), 1_000)
            .expect("repeat record");
        let mut older = snapshot();
        older.used = Some(5.0);
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![older]), 999)
            .expect("older ignored");
        let samples = repository.history_samples(0, 2_000).expect("samples");
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].used, Some(10.0));
        assert_eq!(samples[0].unit, "token");
        assert_eq!(samples[0].metric_key, "quota-0-Token");

        // Untrusted snapshots carry no history values.
        let mut untrusted = snapshot();
        untrusted.status = SnapshotStatus::Unavailable;
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![untrusted]), 1_001)
            .expect("untrusted upsert");
        assert_eq!(
            repository.history_samples(0, 2_000).expect("samples").len(),
            1,
            "untrusted status must not add a history row"
        );
    }

    #[test]
    fn history_prunes_beyond_retention_and_cascades_on_account_delete() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), 1_000)
            .expect("old record");
        // A much later refresh prunes everything older than the retention window.
        let late = 1_000 + HISTORY_RETENTION_SECS + 60;
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), late)
            .expect("late record");
        let samples = repository.history_samples(0, late + 1).expect("samples");
        assert_eq!(samples.len(), 1, "only the fresh observation survives");
        assert_eq!(samples[0].observed_at, late);

        repository.delete_account("account-1").expect("delete");
        assert_eq!(
            repository.history_samples(0, late + 1).expect("samples"),
            [],
            "history rows cascade with the account"
        );
    }

    /// The retention cut is exact: an observation exactly at the cutoff
    /// (`now - retention`) stays, one second older is pruned. The heatmap's
    /// visible window depends on this boundary being inclusive.
    #[test]
    fn history_retention_boundary_is_inclusive_of_the_cutoff() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        let now = 100_000_000_u64;
        let cutoff = now - HISTORY_RETENTION_SECS;
        // The monotonic guard requires ascending insertions per account.
        let just_outside = cutoff - 1;
        repository
            .upsert_snapshot_set(
                "account-1",
                &QuotaSnapshotSet::new(vec![snapshot()]),
                just_outside,
            )
            .expect("oldest record");
        repository
            .upsert_snapshot_set(
                "account-1",
                &QuotaSnapshotSet::new(vec![snapshot()]),
                cutoff,
            )
            .expect("record exactly at the cutoff");
        // A fresh refresh triggers the prune pass over everything older
        // than `now - retention`.
        repository
            .upsert_snapshot_set("account-1", &QuotaSnapshotSet::new(vec![snapshot()]), now)
            .expect("fresh record");
        let samples = repository.history_samples(0, now + 1).expect("samples");
        let observed: Vec<u64> = samples.iter().map(|sample| sample.observed_at).collect();
        assert_eq!(
            observed,
            vec![cutoff, now],
            "the cutoff observation survives; one second older does not"
        );
    }

    #[test]
    fn deleting_the_last_account_removes_its_provider_record() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        repository.delete_account("account-1").expect("delete");
        assert!(
            repository.provider("generic").expect("provider").is_none(),
            "the provider row outlived its last account"
        );
        assert!(
            repository.accounts().expect("accounts").is_empty(),
            "the account must be gone"
        );
    }

    #[test]
    fn a_provider_shared_by_two_accounts_survives_one_deletion() {
        let repository = LocalRepository::open_in_memory().expect("database");
        repository.upsert_provider(&config(), 1).expect("provider");
        repository.upsert_account(&account(), 1).expect("account");
        let mut second = account();
        second.id = "account-2".to_owned();
        repository.upsert_account(&second, 2).expect("account");
        repository.delete_account("account-1").expect("delete");
        assert!(
            repository.provider("generic").expect("provider").is_some(),
            "a referenced provider row must not be cascade-deleted away"
        );
        repository.delete_account("account-2").expect("delete");
        assert!(
            repository.provider("generic").expect("provider").is_none(),
            "the row goes once its last account goes"
        );
    }
}

#[cfg(test)]
mod request_event_tests {
    use super::*;
    use crate::usage::magpie::{MagpieFeed, RequestEvent};

    fn event(id: &str, tokens: u64) -> RequestEvent {
        RequestEvent {
            source_event_id: id.to_owned(),
            occurred_at: "2026-01-02T03:04:05Z".to_owned(),
            account_ref: Some("work".to_owned()),
            agent: Some("claude".to_owned()),
            provider: Some("openai".to_owned()),
            model: Some("gpt-5".to_owned()),
            requested_model: Some("gpt-5".to_owned()),
            served_model: Some("gpt-5".to_owned()),
            input_tokens: Some(tokens),
            output_tokens: Some(2),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: Some(1),
            cost_estimate: Some(0.01),
            currency: Some("USD".to_owned()),
            latency_ms: Some(120),
            ttft_ms: Some(40),
            first_text_ms: Some(50),
            retry_count: Some(0),
            status: Some("ok".to_owned()),
            provenance: Some("test".to_owned()),
        }
    }

    #[test]
    fn feeds_apply_atomically_with_tombstones_and_a_resumable_cursor() {
        let repository = LocalRepository::open_in_memory().expect("open");
        let first = MagpieFeed {
            events: vec![event("e1", 10), event("e2", 20)],
            tombstones: Vec::new(),
            next_cursor: Some("cursor-1".to_owned()),
            has_more: false,
            total: None,
        };
        assert_eq!(
            repository
                .apply_request_feed("magpie", &first, 100)
                .expect("apply"),
            2
        );
        assert_eq!(
            repository.request_event_cursor("magpie").expect("cursor"),
            Some("cursor-1".to_owned())
        );
        let summary = repository
            .request_activity_summary("magpie", 0, 2_000_000_000)
            .expect("summary");
        assert_eq!(summary.request_count, 2);
        assert_eq!(summary.input_tokens, 30);
        assert_eq!(summary.currency.as_deref(), Some("USD"));
        assert!(summary.cost_estimate.is_some());

        // A redelivered event updates instead of duplicating, and a tombstone
        // removes the other row from totals.
        let second = MagpieFeed {
            events: vec![event("e1", 50)],
            tombstones: vec!["e2".to_owned()],
            next_cursor: Some("cursor-2".to_owned()),
            has_more: false,
            total: None,
        };
        repository
            .apply_request_feed("magpie", &second, 200)
            .expect("apply");
        assert_eq!(
            repository.request_event_cursor("magpie").expect("cursor"),
            Some("cursor-2".to_owned())
        );
        let summary = repository
            .request_activity_summary("magpie", 0, 2_000_000_000)
            .expect("summary");
        assert_eq!(summary.request_count, 1);
        assert_eq!(summary.input_tokens, 50);
        assert_eq!(summary.days.len(), 1);
        assert_eq!(summary.days[0].request_count, 1);
    }

    #[test]
    fn different_sources_never_mix_in_one_summary() {
        let repository = LocalRepository::open_in_memory().expect("open");
        repository
            .apply_request_feed(
                "magpie",
                &MagpieFeed {
                    events: vec![event("e1", 10)],
                    tombstones: Vec::new(),
                    next_cursor: None,
                    has_more: false,
                    total: None,
                },
                100,
            )
            .expect("apply");
        let other = repository
            .request_activity_summary("other", 0, 2_000_000_000)
            .expect("summary");
        assert_eq!(other.request_count, 0);
        assert_eq!(other.input_tokens, 0);
    }
}

#[cfg(test)]
mod request_event_retention_tests {
    use super::*;
    use crate::usage::magpie::{MagpieFeed, RequestEvent};

    fn event(id: &str, occurred_at: &str) -> RequestEvent {
        RequestEvent {
            source_event_id: id.to_owned(),
            occurred_at: occurred_at.to_owned(),
            account_ref: None,
            agent: None,
            provider: None,
            model: None,
            requested_model: None,
            served_model: None,
            input_tokens: Some(1),
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            cost_estimate: None,
            currency: None,
            latency_ms: None,
            ttft_ms: None,
            first_text_ms: None,
            retry_count: None,
            status: None,
            provenance: None,
        }
    }

    #[test]
    fn retention_prunes_old_rows_and_clear_removes_the_cursor() {
        let repository = LocalRepository::open_in_memory().expect("open");
        repository
            .apply_request_feed(
                "magpie",
                &MagpieFeed {
                    events: vec![
                        event("old", "2025-01-01T00:00:00Z"),
                        event("mid", "2026-06-01T00:00:00Z"),
                        event("new", "2026-12-01T00:00:00Z"),
                    ],
                    tombstones: Vec::new(),
                    next_cursor: Some("cursor".to_owned()),
                    has_more: false,
                    total: None,
                },
                100,
            )
            .expect("apply");
        let now = 1_800_000_000u64;
        let removed = repository
            .prune_request_events(now, 366 * 86_400, 10)
            .expect("prune");
        assert_eq!(removed, 1);
        let summary = repository
            .request_activity_summary("magpie", 0, u64::MAX / 2)
            .expect("summary");
        assert_eq!(summary.request_count, 2);

        repository
            .prune_request_events(now, 366 * 86_400, 1)
            .expect("prune");
        let summary = repository
            .request_activity_summary("magpie", 0, u64::MAX / 2)
            .expect("summary");
        assert_eq!(summary.request_count, 1);

        assert_eq!(repository.clear_request_events("magpie").expect("clear"), 1);
        assert_eq!(
            repository.request_event_cursor("magpie").expect("cursor"),
            None
        );
        let summary = repository
            .request_activity_summary("magpie", 0, u64::MAX / 2)
            .expect("summary");
        assert_eq!(summary.request_count, 0);
    }
}

fn opt_i64(value: Option<u64>) -> Option<i64> {
    value.and_then(|number| i64::try_from(number).ok())
}

fn opt_u64(value: Option<i64>) -> Option<u64> {
    value.and_then(|number| u64::try_from(number).ok())
}

fn request_filter_clause(
    filter: &RequestActivityFilter,
    start_index: usize,
) -> (String, Vec<String>) {
    use std::fmt::Write as _;
    let mut clause = String::new();
    let mut values = Vec::new();
    let mut index = start_index;
    for (column, value) in [
        ("agent", filter.agent.as_deref()),
        ("provider", filter.provider.as_deref()),
        ("model", filter.model.as_deref()),
    ] {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            let _ = write!(clause, " AND {column} = ?{index}");
            values.push(value.to_owned());
            index += 1;
        }
    }
    (clause, values)
}

#[cfg(test)]
mod request_activity_filter_tests {
    use super::*;
    use crate::usage::magpie::{MagpieAggregate, MagpieFeed, RequestEvent};

    fn event(id: &str, agent: &str, model: &str, reasoning: u64) -> RequestEvent {
        RequestEvent {
            source_event_id: id.to_owned(),
            occurred_at: "2026-01-02T03:04:05Z".to_owned(),
            account_ref: None,
            agent: Some(agent.to_owned()),
            provider: Some("openai".to_owned()),
            model: Some(model.to_owned()),
            requested_model: Some(model.to_owned()),
            served_model: Some(model.to_owned()),
            input_tokens: Some(10),
            output_tokens: Some(2),
            cache_read_tokens: Some(4),
            cache_write_tokens: None,
            reasoning_tokens: Some(reasoning),
            cost_estimate: Some(0.01),
            currency: Some("USD".to_owned()),
            latency_ms: Some(100),
            ttft_ms: Some(40),
            first_text_ms: None,
            retry_count: Some(0),
            status: Some("200".to_owned()),
            provenance: Some("/v1/messages".to_owned()),
        }
    }

    #[test]
    fn filters_apply_to_totals_and_the_request_list() {
        let repository = LocalRepository::open_in_memory().expect("open");
        repository
            .apply_request_feed(
                "magpie",
                &MagpieFeed {
                    events: vec![
                        event("a", "claude", "gpt-5", 3),
                        event("b", "codex", "gpt-5-mini", 1),
                    ],
                    tombstones: Vec::new(),
                    next_cursor: Some("c1".to_owned()),
                    has_more: false,
                    total: None,
                },
                100,
            )
            .expect("apply");
        let filter = RequestActivityFilter {
            agent: Some("codex".to_owned()),
            provider: None,
            model: Some("gpt-5-mini".to_owned()),
        };
        let summary = repository
            .request_activity_summary_filtered("magpie", 0, 2_000_000_000, &filter)
            .expect("summary");
        assert_eq!(summary.request_count, 1);
        assert_eq!(summary.reasoning_tokens, 1);
        assert_eq!(summary.latency_ms_total, 100);
        assert_eq!(summary.ttft_ms_total, 40);
        assert_eq!(summary.cost_estimate, Some(0.01));
        let rows = repository
            .request_activity_events_filtered("magpie", 0, 2_000_000_000, &filter, 10, 0)
            .expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent.as_deref(), Some("codex"));
        assert_eq!(rows[0].reasoning_tokens, Some(1));
        let all = repository
            .request_activity_events_filtered(
                "magpie",
                0,
                2_000_000_000,
                &RequestActivityFilter::default(),
                1,
                0,
            )
            .expect("rows");
        assert_eq!(all.len(), 1);
        let facets = repository
            .request_activity_facets("magpie", 0, 2_000_000_000)
            .expect("facets");
        assert_eq!(facets.agents, vec!["claude", "codex"]);
        assert_eq!(facets.models, vec!["gpt-5", "gpt-5-mini"]);
    }

    #[test]
    fn aggregate_snapshots_round_trip_and_clear_with_the_ledger() {
        let repository = LocalRepository::open_in_memory().expect("open");
        let aggregate = MagpieAggregate {
            period: Some("30d".to_owned()),
            since: Some("2026-01-01T00:00:00Z".to_owned()),
            calls: Some(42),
            errors: Some(1),
            retried: None,
            canceled: Some(0),
            input_tokens: Some(1000),
            output_tokens: Some(200),
            cache_read_tokens: Some(50),
            cache_write_tokens: None,
            reasoning_tokens: Some(25),
            cost_estimate: Some(1.25),
            credits: Some(0.5),
            ttft_ms: Some(900),
            timed: Some(3),
        };
        repository
            .save_request_aggregate("magpie", "30d", &aggregate, 123)
            .expect("save");
        let (stored, fetched_at) = repository
            .request_aggregate("magpie", "30d")
            .expect("read")
            .expect("some");
        assert_eq!(stored, aggregate);
        assert_eq!(fetched_at, 123);
        repository
            .apply_request_feed(
                "magpie",
                &MagpieFeed {
                    events: vec![event("a", "claude", "gpt-5", 3)],
                    tombstones: Vec::new(),
                    next_cursor: None,
                    has_more: false,
                    total: None,
                },
                100,
            )
            .expect("apply");
        repository.clear_request_events("magpie").expect("clear");
        assert!(
            repository
                .request_aggregate("magpie", "30d")
                .expect("read")
                .is_none()
        );
    }
}
