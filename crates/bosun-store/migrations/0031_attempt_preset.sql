-- The preset the attempt's sessions ran with (#9): the card's preset label, else `medium` when
-- the repository's identity defines it. Resolved once at claim, so every session of the item asks
-- for the same one. NULL: no preset, and the model and effort came from the card's and the
-- repository's keys as before. The item report shows it on the attempt's line.
ALTER TABLE attempt ADD COLUMN preset TEXT;
