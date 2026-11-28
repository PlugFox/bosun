//! The last evaluation of heat (#11, part D) of each repository, since migration 0027: one row
//! per repository, so that the daemon decides from stored state when the next evaluation is due
//! and a restart neither delays nor repeats one (#248). [`crate::Write::HeatEvaluated`] stores a
//! written evaluation and its watermark (the newest finished session of the loop it saw, which
//! only grows); [`crate::Write::HeatEvaluationFailed`] stores a failed try and its error,
//! keeping the last evaluation and the watermark. [`Reader::heat_evaluation`] and
//! [`Reader::heat_evaluations`] read the rows; [`Reader::newest_run_end`] reads the newest
//! finished session of a repository, which the watermark is compared with.

use bosun_core::publish::redact;
use bosun_core::{canonical_path, style_of};
use sqlx::sqlite::SqliteConnection;

use crate::error::Error;
use crate::read::Reader;
use crate::writer::repo_at;

/// The longest stored error, in characters.
pub const ERROR_CAP: usize = 500;

/// The stored last evaluation of one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeatEvaluationRow {
    /// The repository's current path key.
    pub repo: String,
    /// The last evaluation that was written; `None` before the first.
    pub at_ms: Option<i64>,
    /// The watermark: the newest `ended_ms` of a session of the loop of this repository an
    /// evaluation saw; `None` while none saw one.
    pub run_ms: Option<i64>,
    /// The last try, successful or not.
    pub tried_ms: i64,
    /// How long the last successful evaluation took to read and detect, without its write.
    pub took_ms: Option<i64>,
    /// Why the last try failed; `None` after a success.
    pub error: Option<String>,
}

/// The id of the repository at path key `repo` (or a path it was configured at before), or a
/// refusal that names `what`.
async fn repo_id(conn: &mut SqliteConnection, repo: &str, what: &str) -> Result<i64, Error> {
    let key = canonical_path(repo, style_of(repo));
    repo_at(conn, &key)
        .await?
        .ok_or_else(|| Error::Refused(format!("{what} is not stored: unknown repository {repo}")))
}

/// Stores the evaluation of `repo` written at `at_ms`: the try and the evaluation at `at_ms`,
/// no error, and the larger of the stored and the new watermark.
pub(crate) async fn evaluated(
    conn: &mut SqliteConnection,
    repo: &str,
    at_ms: i64,
    run_ms: Option<i64>,
    took_ms: Option<i64>,
) -> Result<(), Error> {
    let repo_id = repo_id(conn, repo, "heat evaluation").await?;
    // SQLite's `max` of a NULL is NULL: the `coalesce` keeps whichever watermark exists.
    sqlx::query!(
        "INSERT INTO heat_evaluation (repo_id, at_ms, run_ms, tried_ms, took_ms, error)
         VALUES (?1, ?2, ?3, ?2, ?4, NULL)
         ON CONFLICT (repo_id) DO UPDATE SET
             at_ms = excluded.at_ms,
             run_ms = coalesce(max(heat_evaluation.run_ms, excluded.run_ms),
                               heat_evaluation.run_ms, excluded.run_ms),
             tried_ms = excluded.tried_ms,
             took_ms = excluded.took_ms,
             error = NULL",
        repo_id,
        at_ms,
        run_ms,
        took_ms,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// `error`, redacted, cut to [`ERROR_CAP`] characters.
fn stored_error(error: &str) -> String {
    redact(error).chars().take(ERROR_CAP).collect()
}

/// Stores a failed try of the evaluation of `repo` at `at_ms` and why: the last evaluation and
/// the watermark stay.
pub(crate) async fn failed(
    conn: &mut SqliteConnection,
    repo: &str,
    at_ms: i64,
    error: &str,
) -> Result<(), Error> {
    let repo_id = repo_id(conn, repo, "heat evaluation failure").await?;
    let error = stored_error(error);
    sqlx::query!(
        "INSERT INTO heat_evaluation (repo_id, at_ms, run_ms, tried_ms, took_ms, error)
         VALUES (?1, NULL, NULL, ?2, NULL, ?3)
         ON CONFLICT (repo_id) DO UPDATE SET
             tried_ms = excluded.tried_ms,
             error = excluded.error",
        repo_id,
        at_ms,
        error,
    )
    .execute(conn)
    .await?;
    Ok(())
}

impl Reader {
    /// The last evaluation of the repository at path key `repo`; `None` before its first try
    /// and for an unknown repository.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn heat_evaluation(&self, repo: &str) -> Result<Option<HeatEvaluationRow>, Error> {
        let key = canonical_path(repo, style_of(repo));
        let mut conn = self.pool.acquire().await?;
        let Some(repo_id) = repo_at(&mut conn, &key).await? else {
            return Ok(None);
        };
        let row = sqlx::query!(
            r#"SELECT r.path, h.at_ms, h.run_ms, h.tried_ms, h.took_ms, h.error
               FROM heat_evaluation h JOIN repo r ON r.id = h.repo_id
               WHERE h.repo_id = ?"#,
            repo_id,
        )
        .fetch_optional(&mut *conn)
        .await?;
        Ok(row.map(|row| HeatEvaluationRow {
            repo: row.path,
            at_ms: row.at_ms,
            run_ms: row.run_ms,
            tried_ms: row.tried_ms,
            took_ms: row.took_ms,
            error: row.error,
        }))
    }

    /// The last evaluation of every repository that has one, by path.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn heat_evaluations(&self) -> Result<Vec<HeatEvaluationRow>, Error> {
        let rows = sqlx::query!(
            r#"SELECT r.path, h.at_ms, h.run_ms, h.tried_ms, h.took_ms, h.error
               FROM heat_evaluation h JOIN repo r ON r.id = h.repo_id
               ORDER BY r.path"#,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| HeatEvaluationRow {
                repo: row.path,
                at_ms: row.at_ms,
                run_ms: row.run_ms,
                tried_ms: row.tried_ms,
                took_ms: row.took_ms,
                error: row.error,
            })
            .collect())
    }

    /// The newest `ended_ms` at or before `to_ms` of a session of the loop (a `run` row) of an
    /// item of the repository at path key `repo`; `None` when it has none, or is unknown. Read
    /// from the runs themselves: a session's end writes no transition of its item (the next
    /// one comes with the verdict, or never for a session resumed in the same attempt).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn newest_run_end(&self, repo: &str, to_ms: i64) -> Result<Option<i64>, Error> {
        let key = canonical_path(repo, style_of(repo));
        let mut conn = self.pool.acquire().await?;
        let Some(repo_id) = repo_at(&mut conn, &key).await? else {
            return Ok(None);
        };
        Ok(sqlx::query_scalar!(
            r#"SELECT max(run.ended_ms) AS "ended?: i64"
               FROM run
               JOIN attempt a ON a.id = run.attempt_id
               JOIN item i ON i.id = a.item_id
               WHERE i.repo_id = ? AND run.ended_ms <= ?"#,
            repo_id,
            to_ms,
        )
        .fetch_one(&mut *conn)
        .await?)
    }
}

#[cfg(test)]
mod tests;
