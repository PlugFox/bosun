-- Keep the landing log for deduplication and the outbox. A skipped landing has
-- no attempt of its own. The selected landing is fenced by its exact attempt record.
ALTER TABLE batch_check_candidate ADD COLUMN skipped INTEGER NOT NULL DEFAULT 0
    CHECK (skipped IN (0, 1));
