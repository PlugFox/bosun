-- The account's reported limit samples (#334): one row per window of an account, holding
-- only the latest sample by observation time. One database per identity, and an identity has
-- at most one account per provider (#2), so in a database the account is its provider.
--
-- A window is keyed by its bucket and length. A provider can report it in different slots
-- and can omit its reset. History is not kept.
CREATE TABLE limit_sample (
    provider TEXT NOT NULL,
    bucket TEXT NOT NULL CHECK (length(bucket) <= 64),
    window_minutes INTEGER NOT NULL CHECK (window_minutes BETWEEN 1 AND 4294967295),
    used_bp INTEGER NOT NULL CHECK (used_bp BETWEEN 0 AND 10000),
    reset_ms INTEGER,
    observed_ms INTEGER NOT NULL,
    UNIQUE (provider, bucket, window_minutes)
) STRICT;
