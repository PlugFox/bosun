-- Bosun's board (#300, #322), one set of cards per identity. Times are UTC milliseconds.
-- AUTOINCREMENT never reuses an id and continues above the highest id inserted explicitly
-- by an import. A card's rank is shared across all repositories of the identity.
CREATE TABLE card (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    card_key TEXT NOT NULL UNIQUE,
    repo TEXT NOT NULL,
    title TEXT NOT NULL CHECK (title <> ''),
    body TEXT NOT NULL,
    column_name TEXT NOT NULL CHECK (column_name IN (
        'backlog', 'ready', 'in_progress', 'verify', 'done', 'needs_you'
    )),
    rank INTEGER NOT NULL,
    labels_json TEXT NOT NULL DEFAULT '[]' CHECK (json_type(labels_json) = 'array'),
    note TEXT,
    origin TEXT NOT NULL CHECK (origin IN ('user', 'import', 'heat', 'follow-up')),
    origin_key TEXT UNIQUE,
    revision INTEGER NOT NULL DEFAULT 1,
    closed_ms INTEGER,
    archived_ms INTEGER,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    CHECK (repo <> '' OR column_name = 'backlog')
) STRICT;

CREATE INDEX card_rank ON card (rank, id);

-- CHECK cannot use json_each's rows. Check that every array member is a string on writes.
CREATE TRIGGER card_labels_insert BEFORE INSERT ON card
WHEN EXISTS (SELECT 1 FROM json_each(NEW.labels_json) WHERE type <> 'text')
BEGIN
    SELECT RAISE(ABORT, 'card labels must be strings');
END;

CREATE TRIGGER card_labels_update BEFORE UPDATE OF labels_json ON card
WHEN EXISTS (SELECT 1 FROM json_each(NEW.labels_json) WHERE type <> 'text')
BEGIN
    SELECT RAISE(ABORT, 'card labels must be strings');
END;

-- Append-only. Restoring and card links are used by later writes (#342, #343).
CREATE TABLE card_event (
    id INTEGER PRIMARY KEY,
    card_id INTEGER NOT NULL REFERENCES card (id),
    kind TEXT NOT NULL CHECK (kind IN (
        'created', 'edited', 'moved', 'ranked', 'labelled', 'commented', 'closed', 'reopened',
        'archived', 'restored', 'linked', 'unlinked'
    )),
    actor TEXT NOT NULL CHECK (actor IN ('user', 'bosun', 'session', 'import')),
    detail_json TEXT NOT NULL CHECK (json_valid(detail_json)),
    at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX card_event_history ON card_event (card_id, at_ms, id);

-- Keep removed rows so the comment key survives removal and a restart.
CREATE TABLE card_comment (
    id INTEGER PRIMARY KEY,
    card_id INTEGER NOT NULL REFERENCES card (id),
    author TEXT NOT NULL,
    comment_key TEXT,
    body TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    removed_ms INTEGER,
    recreated INTEGER NOT NULL DEFAULT 0,
    UNIQUE (card_id, comment_key)
) STRICT;

CREATE INDEX card_comment_journal ON card_comment (card_id, created_ms, id)
WHERE removed_ms IS NULL;
