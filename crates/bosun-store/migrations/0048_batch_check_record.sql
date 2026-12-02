-- One database per identity. Each check is fenced by an opaque attempt token and belongs
-- to a configured repository and a full Git object ID.
CREATE TABLE batch_check_record (
    id INTEGER PRIMARY KEY,
    repo_id INTEGER NOT NULL REFERENCES repo (id),
    commit_sha TEXT NOT NULL CHECK (length(commit_sha) IN (40, 64)
                                    AND commit_sha NOT GLOB '*[^0-9a-f]*'),
    token TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('queued', 'in_progress', 'passed', 'failed', 'interrupted')),
    queued_ms INTEGER NOT NULL,
    started_ms INTEGER CHECK (started_ms >= queued_ms),
    ended_ms INTEGER CHECK (ended_ms >= coalesce(started_ms, queued_ms)),
    diagnostic TEXT CHECK (length(diagnostic) <= 160),
    CHECK (
        (state = 'queued' AND started_ms IS NULL AND ended_ms IS NULL) OR
        (state = 'in_progress' AND started_ms IS NOT NULL AND ended_ms IS NULL) OR
        (state IN ('passed', 'failed') AND started_ms IS NOT NULL AND ended_ms IS NOT NULL) OR
        (state = 'interrupted' AND ended_ms IS NOT NULL)
    )
) STRICT;

-- An interrupted attempt can be retried. A conclusive result occupies the same slot
-- as a live attempt, so a duplicate enqueue can never replace it.
CREATE UNIQUE INDEX batch_check_record_once ON batch_check_record (repo_id, commit_sha)
    WHERE state <> 'interrupted';
CREATE INDEX batch_check_record_commit ON batch_check_record (repo_id, commit_sha, id);
CREATE INDEX batch_check_record_repo ON batch_check_record (repo_id, id);
CREATE INDEX batch_check_record_passed ON batch_check_record (repo_id, id) WHERE state = 'passed';
