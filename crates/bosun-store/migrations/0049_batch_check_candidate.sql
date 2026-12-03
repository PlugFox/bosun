-- Local landings observed after a repository opted in. The status table records
-- admission once the executor has confirmed the queue is drained.
CREATE TABLE batch_check_candidate (
    id INTEGER PRIMARY KEY,
    repo_id INTEGER NOT NULL REFERENCES repo (id),
    commit_sha TEXT NOT NULL CHECK (length(commit_sha) IN (40, 64)
                                    AND commit_sha NOT GLOB '*[^0-9a-f]*'),
    UNIQUE (repo_id, commit_sha)
) STRICT;

CREATE INDEX batch_check_candidate_repo ON batch_check_candidate (repo_id, id);
