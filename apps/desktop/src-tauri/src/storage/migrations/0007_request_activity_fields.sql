-- Request-level activity fields exposed by Magpie's gateway API and a small
-- aggregate snapshot table for /v1/magpie/usage. Existing rows keep NULL for
-- every new field; nothing is backfilled or guessed.

ALTER TABLE request_events ADD COLUMN agent TEXT;
ALTER TABLE request_events ADD COLUMN requested_model TEXT;
ALTER TABLE request_events ADD COLUMN served_model TEXT;
ALTER TABLE request_events ADD COLUMN reasoning_tokens INTEGER;
ALTER TABLE request_events ADD COLUMN ttft_ms INTEGER;
ALTER TABLE request_events ADD COLUMN first_text_ms INTEGER;
ALTER TABLE request_events ADD COLUMN retry_count INTEGER;
ALTER TABLE request_events ADD COLUMN provenance TEXT;

CREATE TABLE request_activity_aggregates (
    source_id TEXT NOT NULL,
    period TEXT NOT NULL,
    since TEXT,
    fetched_at INTEGER NOT NULL,
    calls INTEGER,
    errors INTEGER,
    retried INTEGER,
    canceled INTEGER,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    reasoning_tokens INTEGER,
    cost_estimate REAL,
    credits REAL,
    ttft_ms INTEGER,
    timed INTEGER,
    PRIMARY KEY (source_id, period)
);
