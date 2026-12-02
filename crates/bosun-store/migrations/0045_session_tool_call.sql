-- Tool events of transcripts that supply a call id but no calling message id.
-- Both sides can arrive in separate ingest batches, with or without timestamps.
CREATE TABLE session_tool_call (
    session_id INTEGER NOT NULL REFERENCES session (id),
    tool_use_key TEXT NOT NULL,
    name TEXT,
    head TEXT,
    call_ts_ms INTEGER,
    result_ts_ms INTEGER,
    result_seen INTEGER NOT NULL CHECK (result_seen IN (0, 1)),
    PRIMARY KEY (session_id, tool_use_key)
) STRICT;
