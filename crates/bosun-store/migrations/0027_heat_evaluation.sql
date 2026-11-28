-- The last evaluation of heat (#11, part D) of each repository, so that the daemon's timer
-- decides from stored state what is due and a restart neither delays nor repeats an evaluation
-- (#248).
--
-- `at_ms` is the last evaluation that was written (NULL: none yet). `run_ms` is the watermark:
-- the newest `ended_ms` of a session of the loop (a `run` row) of this repository that an
-- evaluation saw (NULL: none seen); it only grows. `tried_ms` is the last try, successful or
-- not. `took_ms` is how long the last successful evaluation took to read and detect, without
-- its write. `error` is why the last try failed (at most 500 characters, redacted), NULL after
-- a success; a failure keeps `at_ms` and `run_ms`.
CREATE TABLE heat_evaluation (
    repo_id INTEGER PRIMARY KEY REFERENCES repo (id),
    at_ms INTEGER,
    run_ms INTEGER,
    tried_ms INTEGER NOT NULL,
    took_ms INTEGER CHECK (took_ms IS NULL OR took_ms >= 0),
    error TEXT
) STRICT;
