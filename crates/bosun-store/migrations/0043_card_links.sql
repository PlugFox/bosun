-- One shared cache row per issue in this identity's database.
CREATE TABLE issue (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL COLLATE NOCASE,
    owner TEXT NOT NULL COLLATE NOCASE,
    repo TEXT NOT NULL COLLATE NOCASE,
    number INTEGER NOT NULL CHECK (number > 0),
    node_id TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'closed')),
    author TEXT,
    editor TEXT,
    comments_json TEXT NOT NULL CHECK (
        length(CAST(comments_json AS BLOB)) <= 262144
        AND json_type(comments_json) = 'array' AND json_array_length(comments_json) <= 100
    ),
    comments_cut INTEGER NOT NULL CHECK (comments_cut >= 0),
    updated_at TEXT NOT NULL,
    fetched_ms INTEGER NOT NULL,
    UNIQUE (host, owner, repo, number)
) STRICT;

CREATE TABLE card_link (
    card_id INTEGER PRIMARY KEY REFERENCES card (id),
    issue_id INTEGER NOT NULL REFERENCES issue (id),
    role TEXT NOT NULL CHECK (role IN ('refs', 'closes')),
    inline INTEGER NOT NULL DEFAULT 1 CHECK (inline IN (0, 1)),
    created_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX card_link_issue ON card_link (issue_id);
