-- A label edit can change the membership of a filtered page without moving the card.
CREATE TRIGGER card_page_labels_update AFTER UPDATE OF labels_json ON card
WHEN OLD.labels_json <> NEW.labels_json
BEGIN
    UPDATE card_board_revision SET revision = revision + 1 WHERE id = 1;
END;
