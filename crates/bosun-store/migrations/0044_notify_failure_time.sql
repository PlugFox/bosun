-- Retry deadlines can differ from the order in which sends failed. Keep the time of
-- the last retryable failure for status summaries. Terminal failures use dropped_ms.
ALTER TABLE notify_outbox ADD COLUMN failed_ms INTEGER;
