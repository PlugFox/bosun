-- S1 (#340) proposes remedies for slow attempt steps. Rebuild the CHECK to accept `step`.
CREATE TABLE proposal_new (
    id INTEGER PRIMARY KEY,
    proposal_key TEXT NOT NULL UNIQUE CHECK (proposal_key <> ''),
    dedup_key TEXT NOT NULL CHECK (dedup_key <> ''),
    repo_id INTEGER NOT NULL REFERENCES repo (id),
    provider TEXT NOT NULL CHECK (provider <> ''),
    detector TEXT NOT NULL CHECK (detector <> ''),
    detector_version INTEGER NOT NULL CHECK (detector_version >= 1),
    remedy TEXT NOT NULL CHECK (remedy <> ''),
    subject_kind TEXT NOT NULL
        CHECK (subject_kind IN ('file', 'dir', 'test', 'tool_target', 'command', 'step', 'repo')),
    subject TEXT NOT NULL CHECK (subject <> ''),
    metric TEXT NOT NULL CHECK (metric <> ''),
    unit TEXT NOT NULL CHECK (unit <> ''),
    exactness TEXT NOT NULL CHECK (exactness IN ('exact', 'estimate')),
    baseline_value INTEGER NOT NULL,
    threshold INTEGER NOT NULL,
    target_value INTEGER NOT NULL,
    window_from_ms INTEGER NOT NULL,
    window_to_ms INTEGER NOT NULL,
    sample INTEGER NOT NULL CHECK (sample > 0),
    guard_metric TEXT,
    guard_baseline INTEGER,
    guard_after INTEGER,
    impact_eqv_estimate INTEGER,
    params_json TEXT NOT NULL DEFAULT '{}',
    evidence_json TEXT NOT NULL DEFAULT '[]' CHECK (length(evidence_json) <= 16384),
    state TEXT NOT NULL
        CHECK (state IN ('open', 'published', 'landed', 'measured', 'dismissed', 'expired')),
    created_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    seen_count INTEGER NOT NULL CHECK (seen_count >= 1),
    card_key TEXT,
    issue_number INTEGER,
    published_ms INTEGER,
    item_id INTEGER REFERENCES item (id),
    landed_sha TEXT,
    landed_ms INTEGER,
    landed_how TEXT CHECK (landed_how IN ('item', 'marker', 'manual')),
    followup_due_ms INTEGER,
    after_value INTEGER,
    after_sample INTEGER,
    measured_ms INTEGER,
    outcome TEXT CHECK (outcome IN ('reached', 'moved', 'not_moved', 'insufficient')),
    dismissed_ms INTEGER,
    dismiss_reason TEXT,
    followup_posted_ms INTEGER,
    CHECK (window_to_ms > window_from_ms),
    CHECK ((guard_metric IS NULL) = (guard_baseline IS NULL)),
    CHECK (state NOT IN ('landed', 'measured') OR (landed_ms IS NOT NULL AND landed_how IS NOT NULL)),
    CHECK ((state = 'measured') = (outcome IS NOT NULL AND measured_ms IS NOT NULL)),
    CHECK ((state = 'dismissed') = (dismissed_ms IS NOT NULL))
) STRICT;

-- Every column keeps its position, including the follow-up posting time added in 0030.
INSERT INTO proposal_new SELECT * FROM proposal;
DROP TABLE proposal;
ALTER TABLE proposal_new RENAME TO proposal;

CREATE UNIQUE INDEX proposal_active ON proposal (repo_id, dedup_key)
    WHERE state IN ('open', 'published', 'landed');
CREATE INDEX proposal_repo ON proposal (repo_id, state);
