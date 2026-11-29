-- The background tasks (commands, subagents) a session left running at its exit (#201), as its
-- runner counted them from the session's output. NULL means not read: a run ended before this
-- column, or by a runner that does not read it.
ALTER TABLE run ADD COLUMN background_out INTEGER CHECK (background_out >= 0);
