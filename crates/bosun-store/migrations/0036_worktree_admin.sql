-- The worktree's administrative directory in the daemon's clone, recorded at creation.
-- Older rows can recover it from the clone's worktree records.
ALTER TABLE worktree ADD COLUMN admin TEXT;
