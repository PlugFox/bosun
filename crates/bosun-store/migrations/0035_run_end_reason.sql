-- Why a session ended as it did, in a line (#308): the reason its runner gave for a crash, or
-- why the daemon killed it (a resumed session that reported another provider's session than the
-- one it is bound to names both ids). NULL for an end that has none (a success, a limit) and
-- for a run ended before this column.
ALTER TABLE run ADD COLUMN end_reason TEXT;
