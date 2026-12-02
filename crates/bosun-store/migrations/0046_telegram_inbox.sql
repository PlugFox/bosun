-- One high-water mark per Telegram bot in this identity. Telegram acknowledges update_id
-- when getUpdates receives a higher offset. Keep the mark before dispatching a command.
-- Telegram can reset its update IDs after a week without updates, so keep the mark's time too.
CREATE TABLE telegram_inbox (
    bot_id INTEGER PRIMARY KEY CHECK (bot_id > 0),
    update_id INTEGER NOT NULL CHECK (update_id >= 0),
    recorded_s INTEGER NOT NULL
) STRICT;
