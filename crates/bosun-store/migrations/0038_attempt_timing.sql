-- The loop's timing of an ended attempt (#255, #320): one row with its wall time and one
-- row per step and nesting with the number of spans, their elapsed time and their git
-- process count. Times are in milliseconds. The sums of outermost steps account for the
-- part of the wall time the loop timed; nested steps describe work inside those spans.
-- The rows are written together at the attempt's end; a replayed write adds nothing.
CREATE TABLE attempt_timing (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempt (id),
    total_ms INTEGER NOT NULL CHECK (total_ms >= 0),
    recorded_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE attempt_step (
    attempt_id INTEGER NOT NULL REFERENCES attempt (id),
    step TEXT NOT NULL,
    nested INTEGER NOT NULL CHECK (nested IN (0, 1)),
    spans INTEGER NOT NULL CHECK (spans >= 1),
    elapsed_ms INTEGER NOT NULL CHECK (elapsed_ms >= 0),
    git INTEGER NOT NULL CHECK (git >= 0),
    UNIQUE (attempt_id, step, nested)
) STRICT;
