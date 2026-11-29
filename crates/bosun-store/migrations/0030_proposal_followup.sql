-- When the follow-up comment of a measured heat proposal reached the board (#11 D, #275): set
-- once, only on a `measured` row, after the keyed comment was written. `NULL` while the comment
-- is pending (or never to be posted: no issue to post it on, or publishing is off).
ALTER TABLE proposal ADD COLUMN followup_posted_ms INTEGER;
