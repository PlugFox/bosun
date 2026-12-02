//! Durable Telegram update acknowledgements and the draft planner's board projection.

use sqlx::sqlite::SqliteConnection;

use crate::error::from_db;
use crate::{CardColumn, Error, Reader};

/// The only board fields available to the Telegram draft planner.
#[derive(Debug, PartialEq, Eq)]
pub struct TelegramDraftCard {
    pub id: u64,
    pub column: CardColumn,
    pub title: Option<String>,
}

impl Reader {
    /// The last claimed update ID and the time (Unix seconds) it was recorded.
    ///
    /// # Errors
    ///
    /// The query failed.
    pub async fn telegram_cursor(&self, bot_id: i64) -> Result<Option<(i64, i64)>, Error> {
        Ok(sqlx::query_as!(
            Cursor,
            "SELECT update_id, recorded_s FROM telegram_inbox WHERE bot_id = ?",
            bot_id,
        )
        .fetch_optional(&self.pool)
        .await?
        .map(|cursor| (cursor.update_id, cursor.recorded_s)))
    }

    /// Up to 24 unarchived cards in rank order. Titles, when requested, are capped at 80 characters.
    ///
    /// # Errors
    /// The query failed or a card's id or column was invalid.
    pub async fn telegram_draft_cards(
        &self,
        include_titles: bool,
    ) -> Result<Vec<TelegramDraftCard>, Error> {
        let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT id, column_name, CASE WHEN ? THEN substr(title, 1, 80) END
             FROM card WHERE archived_ms IS NULL ORDER BY rank, id LIMIT 24",
        )
        .bind(include_titles)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id, column, title)| {
                Ok(TelegramDraftCard {
                    id: from_db(id, "the card id")?,
                    column: CardColumn::parse(&column)
                        .ok_or_else(|| Error::Corrupt(format!("card column: {column}")))?,
                    title,
                })
            })
            .collect()
    }
}

struct Cursor {
    update_id: i64,
    recorded_s: i64,
}

pub(crate) async fn acknowledge(
    conn: &mut SqliteConnection,
    bot_id: i64,
    update_id: i64,
    now_s: i64,
    keep_after_s: i64,
) -> Result<bool, Error> {
    let result = sqlx::query!(
        "INSERT INTO telegram_inbox (bot_id, update_id, recorded_s) VALUES (?, ?, ?)
         ON CONFLICT (bot_id) DO UPDATE SET
             update_id = excluded.update_id, recorded_s = excluded.recorded_s
         WHERE telegram_inbox.update_id < excluded.update_id OR telegram_inbox.recorded_s < ?",
        bot_id,
        update_id,
        now_s,
        keep_after_s,
    )
    .execute(conn)
    .await?;
    Ok(result.rows_affected() != 0)
}
