-- A scheduler observation depends on the selected repository's board, including edits
-- that leave its page order intact. Changes in sibling repositories do not invalidate it.
CREATE TABLE ready_board_revision (
    repo TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1
) STRICT;

CREATE TRIGGER ready_board_insert AFTER INSERT ON card BEGIN
    INSERT INTO ready_board_revision (repo) VALUES (NEW.repo)
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER ready_board_delete AFTER DELETE ON card BEGIN
    INSERT INTO ready_board_revision (repo) VALUES (OLD.repo)
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER ready_board_update AFTER UPDATE ON card
WHEN OLD.repo <> NEW.repo OR OLD.column_name <> NEW.column_name OR OLD.rank <> NEW.rank
    OR OLD.body <> NEW.body OR OLD.title <> NEW.title OR OLD.labels_json <> NEW.labels_json
    OR OLD.closed_ms IS NOT NEW.closed_ms OR OLD.archived_ms IS NOT NEW.archived_ms
BEGIN
    INSERT INTO ready_board_revision (repo) VALUES (OLD.repo)
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
    INSERT INTO ready_board_revision (repo) SELECT NEW.repo WHERE NEW.repo <> OLD.repo
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER ready_board_link AFTER INSERT ON card_link BEGIN
    INSERT INTO ready_board_revision (repo) SELECT repo FROM card WHERE id = NEW.card_id
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER ready_board_unlink AFTER DELETE ON card_link BEGIN
    INSERT INTO ready_board_revision (repo) SELECT repo FROM card WHERE id = OLD.card_id
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER ready_board_issue_state AFTER UPDATE OF state ON issue
WHEN OLD.state <> NEW.state BEGIN
    INSERT INTO ready_board_revision (repo)
    SELECT DISTINCT card.repo FROM card JOIN card_link ON card.id = card_link.card_id
    WHERE card_link.issue_id = NEW.id
    ON CONFLICT (repo) DO UPDATE SET revision = revision + 1;
END;
