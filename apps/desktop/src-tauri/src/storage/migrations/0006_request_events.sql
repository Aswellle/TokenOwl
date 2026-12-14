-- Optional Magpie gateway request ledger. This is a third, distinct source
-- of activity data: it never merges with local agent session tokens or with
-- provider-reported quota. Tombstones are soft deletes so a re-delivered
-- event cannot resurrect a row the gateway removed.

CREATE TABLE request_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id TEXT NOT NULL,
    source_event_id TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    occurred_at_unix INTEGER NOT NULL,
    account_ref TEXT,
    provider TEXT,
    model TEXT,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    cost_estimate REAL,
    currency TEXT,
    latency_ms INTEGER,
    status TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    UNIQUE (source_id, source_event_id)
);

CREATE INDEX request_events_time_idx
    ON request_events(occurred_at_unix);
CREATE INDEX request_events_source_idx
    ON request_events(source_id, occurred_at_unix);

CREATE TABLE request_event_cursors (
    source_id TEXT PRIMARY KEY,
    cursor TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
