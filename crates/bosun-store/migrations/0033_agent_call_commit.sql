-- no-transaction
-- The agent's `commit` tool (#299): a session whose agent cannot commit itself (a Codex sandbox
-- refuses the linked worktree's gitdir) asks the daemon to commit for it through `bosun-mcp`.
-- Each call is a row of `agent_call` of kind `commit`, with its message as the body and the
-- commit it made in `commit_sha` (`NULL` when nothing was committed: nothing staged, a
-- protected path staged, the cap). `commit_sha` is `NULL` for every other kind.
--
-- SQLite cannot change a CHECK constraint, so `agent_call` is rebuilt as migration 24 rebuilds
-- its tables: outside sqlx's transaction, foreign keys off, the rebuild in a transaction of its
-- own, every id and every column copied, keys on again. Every other column and constraint is as
-- migration 5 made it (no later migration touched it; no table references `agent_call`).
--
-- Outside sqlx's transaction, the script commits before sqlx records it in `_sqlx_migrations`:
-- a daemon that dies in between leaves the rebuilt table without the record, and the next open
-- runs this script again. It re-runs cleanly: the rebuild copies every row and column of
-- migration 5's table, and no `commit` row exists that early (no daemon has written a call
-- since).
PRAGMA foreign_keys = OFF;

BEGIN;

CREATE TABLE agent_call_new (
    id INTEGER PRIMARY KEY,
    attempt_id INTEGER NOT NULL REFERENCES attempt (id),
    kind TEXT NOT NULL CHECK (kind IN ('summary', 'question', 'note', 'commit')),
    body TEXT NOT NULL,
    -- A summary's decisions and follow-ups: JSON arrays of strings.
    decisions_json TEXT,
    followups_json TEXT,
    -- A question blocks the item.
    blocking INTEGER CHECK (blocking IN (0, 1)),
    head_sha TEXT,
    refused INTEGER NOT NULL DEFAULT 0 CHECK (refused IN (0, 1)),
    ts_ms INTEGER NOT NULL,
    -- The commit a `commit` call made.
    commit_sha TEXT,
    CHECK ((kind = 'question') = (blocking IS NOT NULL)),
    CHECK (kind = 'commit' OR commit_sha IS NULL)
) STRICT;

INSERT INTO agent_call_new (
    id, attempt_id, kind, body, decisions_json, followups_json, blocking, head_sha, refused,
    ts_ms)
SELECT
    id, attempt_id, kind, body, decisions_json, followups_json, blocking, head_sha, refused,
    ts_ms
FROM agent_call;

DROP TABLE agent_call;

ALTER TABLE agent_call_new RENAME TO agent_call;

CREATE INDEX agent_call_attempt ON agent_call (attempt_id, kind);

COMMIT;

PRAGMA foreign_keys = ON;
