-- The event that put a card in Done records its completion. Legacy imports can
-- start in Done without a completion event. Keep their time NULL.
ALTER TABLE card ADD COLUMN completed_ms INTEGER;
ALTER TABLE card ADD COLUMN title_folded TEXT;

UPDATE card SET completed_ms = (
    SELECT at_ms FROM card_event
    WHERE card_id = card.id AND (
        (kind = 'moved' AND json_extract(detail_json, '$.to') = 'done') OR
        (kind = 'created' AND actor <> 'import' AND json_extract(detail_json, '$.column') = 'done')
    ) ORDER BY id DESC LIMIT 1
) WHERE column_name = 'done';

CREATE TRIGGER card_completion_event AFTER INSERT ON card_event
WHEN (NEW.kind = 'moved' AND (
          json_extract(NEW.detail_json, '$.to') = 'done' OR
          json_extract(NEW.detail_json, '$.from') = 'done'
      )) OR (NEW.kind = 'created' AND NEW.actor <> 'import' AND
             json_extract(NEW.detail_json, '$.column') = 'done')
BEGIN
    UPDATE card SET completed_ms = CASE
        WHEN NEW.kind = 'created' OR json_extract(NEW.detail_json, '$.to') = 'done' THEN NEW.at_ms
    END WHERE id = NEW.card_id AND (column_name = 'done' OR completed_ms IS NOT NULL);
END;

-- Reverse the signed integer keys for Done to use one ascending keyset across
-- columns. Unknown completions sort after all dated completions, by ID alone.
ALTER TABLE card ADD COLUMN page_group INTEGER GENERATED ALWAYS AS (
    CASE WHEN column_name <> 'done' THEN 0 WHEN completed_ms IS NOT NULL THEN 1 ELSE 2 END
) VIRTUAL;
ALTER TABLE card ADD COLUMN page_order INTEGER GENERATED ALWAYS AS (
    CASE WHEN column_name = 'done' THEN coalesce(~completed_ms, 0) ELSE rank END
) VIRTUAL;
ALTER TABLE card ADD COLUMN page_id INTEGER GENERATED ALWAYS AS (
    CASE WHEN column_name = 'done' THEN ~id ELSE id END
) VIRTUAL;

CREATE INDEX card_page_order ON card (page_group, page_order, page_id);
CREATE INDEX card_column_page_order ON card (column_name, page_group, page_order, page_id);

-- Invalidate cursors conservatively for the whole identity when membership or
-- ordering can change. Projection-only changes do not affect the keyset.
CREATE TABLE card_board_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL
) STRICT;
INSERT INTO card_board_revision VALUES (1, 0);

CREATE TRIGGER card_page_insert AFTER INSERT ON card
BEGIN
    UPDATE card_board_revision SET revision = revision + 1 WHERE id = 1;
END;

CREATE TRIGGER card_page_delete AFTER DELETE ON card
BEGIN
    UPDATE card_board_revision SET revision = revision + 1 WHERE id = 1;
END;

CREATE TRIGGER card_page_update AFTER UPDATE OF repo, title, column_name, rank, archived_ms, completed_ms ON card
WHEN OLD.repo <> NEW.repo OR OLD.title <> NEW.title OR OLD.column_name <> NEW.column_name OR
     OLD.rank <> NEW.rank OR (OLD.archived_ms IS NULL) <> (NEW.archived_ms IS NULL) OR
     OLD.completed_ms IS NOT NEW.completed_ms
BEGIN
    UPDATE card_board_revision SET revision = revision + 1 WHERE id = 1;
END;
