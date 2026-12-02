//! Durable Telegram update acknowledgements in one identity's database.

use sqlx::sqlite::SqliteConnection;

use crate::{Error, Reader};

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
