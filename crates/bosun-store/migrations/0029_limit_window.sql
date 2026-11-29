-- The account's limit windows (#10, stage 4): one row per window of a provider the daemon saw
-- at its limit, so that the account's other repositories can be held until its reset (#269)
-- and the window can be shown. One database per identity, and an identity has at most one
-- account per provider (#2), so in a database the account is its provider.
--
-- `kind` is the window as the provider named it (`five_hour`, `seven_day`, ...; `other` when
-- it named none), at most 64 characters. The provider reports only the reset, so `start_ms` is
-- the observed start: when bosun first saw the window at its limit, not the window's real
-- start; the same window seen again keeps its first sighting. `source` is `reported` for a
-- reset parsed from the provider's output; `inferred` is kept for windows learned from spend
-- (later, #10) and nothing writes it yet. The spend observed inside a window (#10) is not a
-- column yet.
CREATE TABLE limit_window (
    id INTEGER PRIMARY KEY,
    provider TEXT NOT NULL,          -- the runner's provider: `claude`
    kind TEXT NOT NULL,              -- as the provider named it; `other` when it named none
    start_ms INTEGER NOT NULL,       -- the observed start: when bosun first saw the limit
    reset_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('reported', 'inferred')),
    UNIQUE (provider, kind, reset_ms)
) STRICT;
