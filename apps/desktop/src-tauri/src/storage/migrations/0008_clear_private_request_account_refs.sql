-- Remove provider account labels that an earlier local build mapped into
-- request_events. The whitelist never populates this column again.
UPDATE request_events SET account_ref = NULL WHERE account_ref IS NOT NULL;
