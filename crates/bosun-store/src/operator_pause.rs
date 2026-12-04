//! The operator's admission pauses in one identity's database.

use sqlx::SqliteConnection;

use crate::{Error, Reader};

impl Reader {
    /// The manual pauses recorded for this identity. `None` is the identity-wide pause.
    ///
    /// # Errors
    ///
    /// The database could not be read.
    pub async fn operator_pauses(&self) -> Result<Vec<Option<String>>, Error> {
        let scopes = sqlx::query_scalar!("SELECT scope FROM operator_pause")
            .fetch_all(&self.pool)
            .await?;
        Ok(scopes
            .into_iter()
            .map(|scope| (!scope.is_empty()).then_some(scope))
            .collect())
    }
}

/// Commit this operator command with a WAL sync before acknowledging it. The writer owns
/// this connection, so no other command can run while synchronous mode is raised.
pub(crate) async fn set(
    conn: &mut SqliteConnection,
    repo: Option<&str>,
    paused: bool,
) -> Result<(), Error> {
    let scope = repo.unwrap_or_default();
    sqlx::query("PRAGMA synchronous = FULL")
        .execute(&mut *conn)
        .await?;
    let result = if paused {
        sqlx::query!(
            "INSERT INTO operator_pause (scope) VALUES (?) ON CONFLICT DO NOTHING",
            scope
        )
        .execute(&mut *conn)
        .await
    } else {
        sqlx::query!("DELETE FROM operator_pause WHERE scope = ?", scope)
            .execute(&mut *conn)
            .await
    };
    // Keeping FULL is safe if restoring the usual mode fails. The command's outcome is
    // already determined by the write above.
    let _ = sqlx::query("PRAGMA synchronous = NORMAL")
        .execute(conn)
        .await;
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, Store};
    use sqlx::{Connection, sqlite::SqliteConnectOptions};

    #[tokio::test]
    async fn a_failed_operator_pause_write_leaves_the_previous_scopes_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.db");
        let store = Store::open(&path, Options::default()).await.unwrap();
        store
            .writer()
            .set_operator_pause(Some("held"), true)
            .await
            .unwrap();
        store.close().await.unwrap();

        let mut conn = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TRIGGER refuse_pause BEFORE INSERT ON operator_pause
             BEGIN SELECT RAISE(ABORT, 'cannot pause'); END;
             CREATE TRIGGER refuse_resume BEFORE DELETE ON operator_pause
             BEGIN SELECT RAISE(ABORT, 'cannot resume'); END;",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();

        let store = Store::open(&path, Options::default()).await.unwrap();
        assert!(store.writer().set_operator_pause(None, true).await.is_err());
        assert!(
            store
                .writer()
                .set_operator_pause(Some("held"), false)
                .await
                .is_err()
        );
        assert_eq!(
            store.reader().operator_pauses().await.unwrap(),
            [Some("held".to_owned())]
        );
        store.close().await.unwrap();
    }
}
