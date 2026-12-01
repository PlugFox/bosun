-- The daemon's command guard note for the next session of this attempt. Kept with the run
-- end so a restart between stopping a command and resuming its thread keeps the explanation.
ALTER TABLE run ADD COLUMN resume_note TEXT;
