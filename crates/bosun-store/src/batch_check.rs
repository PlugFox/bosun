//! Full post-batch check records. Queue order is durable, and an attempt handle can advance
//! only its own row. There is one live or conclusive check per repository and exact commit.

use std::collections::BTreeMap;

use sqlx::{Connection, SqliteConnection};

use crate::notify::{self, NewNotice, REPO_BATCH_RESULT};
use crate::{Error, Reader, Writer};

const INTERRUPTED: &str = "Full check interrupted";
const DIAGNOSTIC_CAP: usize = 160;
// Mutant (`mutant_follow_batch_runs_same_commit_twice`): an interrupted check is eligible
// again even though the scheduler already admitted it.
const EXCLUDE_INTERRUPTED: bool =
    !bosun_mutant::mutant!("mutant_follow_batch_runs_same_commit_twice");

/// A complete SHA-1 or SHA-256 Git object ID, stored in lowercase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCheckCommit(String);

impl BatchCheckCommit {
    /// Rejects abbreviations, ref names and arbitrary text.
    #[must_use]
    pub fn parse(sha: &str) -> Option<Self> {
        (matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(sha.to_ascii_lowercase()))
    }

    /// The canonical object ID.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The opaque handle issued only to a successful enqueue. Keep it with that check's work.
#[derive(Debug)]
pub struct BatchCheckAttempt(String);

/// A check's published lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "snake_case")]
pub enum BatchCheckState {
    Queued,
    InProgress,
    Passed,
    Failed,
    Interrupted,
}

/// The outcome supplied when a started check ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchCheckOutcome {
    Passed,
    Failed { exit_code: Option<i32> },
    TimedOut,
    Interrupted,
}

impl BatchCheckOutcome {
    fn state(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed { .. } | Self::TimedOut => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    fn diagnostic(self, output: &str) -> Option<String> {
        // Mutant (`mutant_follow_batch_report_exposes_raw_output`): use process output as the
        // persisted diagnostic. In production every message comes from structured data.
        if bosun_mutant::mutant!("mutant_follow_batch_report_exposes_raw_output") {
            return Some(output.chars().take(DIAGNOSTIC_CAP).collect());
        }
        match self {
            Self::Passed => None,
            Self::Failed {
                exit_code: Some(code),
            } => Some(format!("Full check exited with code {code}")),
            Self::Failed { exit_code: None } => Some("Full check failed".to_owned()),
            Self::TimedOut => Some("Full check timed out".to_owned()),
            Self::Interrupted => Some(INTERRUPTED.to_owned()),
        }
    }
}

/// The public data of one attempt. The attempt handle is private to its writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCheckRow {
    pub commit: String,
    pub state: BatchCheckState,
    pub queued_ms: i64,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub diagnostic: Option<String>,
}

/// One repository's check history heads, read in one snapshot.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BatchCheckHistory {
    pub check: Option<BatchCheckRow>,
    pub last_attempt: Option<BatchCheckRow>,
    pub last_successful_commit: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Change {
    Queue {
        repo: String,
        commit: BatchCheckCommit,
        at_ms: i64,
    },
    Start {
        token: String,
        at_ms: i64,
    },
    Finish {
        token: String,
        at_ms: i64,
        outcome: BatchCheckOutcome,
        diagnostic: Option<String>,
    },
}

impl Writer {
    /// Queues a check in a named repository of this identity. A retry while it is still queued
    /// returns the same handle. Returns `None` for an unknown repo or an already started or
    /// conclusively finished check.
    ///
    /// # Errors
    ///
    /// A database error, or the store is closed.
    pub async fn queue_batch_check(
        &self,
        repo: &str,
        commit: &BatchCheckCommit,
        at_ms: i64,
    ) -> Result<Option<BatchCheckAttempt>, Error> {
        self.change_batch_check(Change::Queue {
            repo: repo.to_owned(),
            commit: commit.clone(),
            at_ms,
        })
        .await
        .map(|token| token.map(BatchCheckAttempt))
    }

    /// Starts a queued attempt. Only the caller that gets `true` may run it.
    ///
    /// # Errors
    ///
    /// A database error, or the store is closed.
    pub async fn start_batch_check(
        &self,
        attempt: &BatchCheckAttempt,
        at_ms: i64,
    ) -> Result<bool, Error> {
        self.change_batch_check(Change::Start {
            token: attempt.0.clone(),
            at_ms,
        })
        .await
        .map(|token| token.is_some())
    }

    /// Publishes the outcome only if this attempt is still in progress. For a remembered
    /// landing, the result and its subscribed outbox rows commit together. The diagnostic is
    /// derived from the outcome; stdout and stderr are discarded before the writer sees them.
    ///
    /// # Errors
    ///
    /// A database error, or the store is closed.
    pub async fn finish_batch_check(
        &self,
        attempt: &BatchCheckAttempt,
        at_ms: i64,
        outcome: BatchCheckOutcome,
        output: &str,
    ) -> Result<bool, Error> {
        self.change_batch_check(Change::Finish {
            token: attempt.0.clone(),
            at_ms,
            outcome,
            diagnostic: outcome.diagnostic(output),
        })
        .await
        .map(|token| token.is_some())
    }
}

pub(crate) async fn apply(
    conn: &mut SqliteConnection,
    change: Change,
) -> Result<Option<String>, Error> {
    let token = match change {
        Change::Queue {
            repo,
            commit,
            at_ms,
        } => {
            let sha = commit.as_str();
            sqlx::query_scalar!(
                r#"INSERT INTO batch_check_record (repo_id, commit_sha, token, state, queued_ms)
                   SELECT r.id, ?2, hex(randomblob(16)), 'queued', ?3 FROM repo r WHERE r.name = ?1
                   ON CONFLICT (repo_id, commit_sha) WHERE state <> 'interrupted'
                   DO UPDATE SET state = excluded.state WHERE batch_check_record.state = 'queued'
                   RETURNING token AS "token!: String""#,
                repo,
                sha,
                at_ms,
            )
            .fetch_optional(conn)
            .await?
        }
        Change::Start { token, at_ms } => {
            sqlx::query_scalar!(
                r#"UPDATE batch_check_record
                   SET state = 'in_progress', started_ms = max(queued_ms, ?2)
                   WHERE token = ?1 AND state = 'queued' RETURNING token"#,
                token,
                at_ms,
            )
            .fetch_optional(conn)
            .await?
        }
        Change::Finish {
            token,
            at_ms,
            outcome,
            diagnostic,
        } => {
            let state = outcome.state();
            let mut tx = conn.begin().await?;
            let finished = sqlx::query_scalar!(
                r#"UPDATE batch_check_record
                   SET state = ?3, ended_ms = max(started_ms, ?2), diagnostic = ?4
                   WHERE token = ?1 AND state = 'in_progress' RETURNING token"#,
                token,
                at_ms,
                state,
                diagnostic,
            )
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(token) = &finished {
                queue_result(&mut tx, token, Some(outcome)).await?;
            }
            tx.commit().await?;
            finished
        }
    };
    Ok(token)
}

pub(crate) async fn recover(conn: &mut SqliteConnection, at_ms: i64) -> Result<(), Error> {
    let recovered = sqlx::query!(
        "UPDATE batch_check_record
         SET state = 'interrupted', ended_ms = max(coalesce(started_ms, queued_ms), ?1),
             diagnostic = ?2
         WHERE state IN ('queued', 'in_progress') RETURNING token, repo_id",
        at_ms,
        INTERRUPTED,
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in recovered {
        // Mutant (`mutant_next_batch_consumes_newer_landings`): recovery consumes all
        // landings in the repository, including those recorded after admission.
        if bosun_mutant::mutant!("mutant_next_batch_consumes_newer_landings") {
            skip_landings_before(conn, row.repo_id, i64::MAX).await?;
        }
        queue_result(conn, &row.token, None).await?;
    }
    Ok(())
}

/// Queue only persisted results of remembered local landings. The caller owns the transaction.
/// Startup recovery supplies no outcome or measured completion time.
async fn queue_result(
    conn: &mut SqliteConnection,
    token: &str,
    outcome: Option<BatchCheckOutcome>,
) -> Result<(), Error> {
    let Some(row) = sqlx::query!(
        "SELECT b.repo_id, r.name, b.commit_sha, b.started_ms, b.ended_ms
         FROM batch_check_record b JOIN repo r ON r.id = b.repo_id
         JOIN batch_check_candidate c ON c.repo_id = b.repo_id AND c.commit_sha = b.commit_sha
         WHERE b.token = ?",
        token,
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(());
    };
    let (Some(repo), Some(at_ms)) = (row.name, row.ended_ms) else {
        return Ok(());
    };
    let status = match outcome {
        None | Some(BatchCheckOutcome::Interrupted) => "stalled",
        Some(outcome) => outcome.state(),
    };
    let mut key = format!(
        "{REPO_BATCH_RESULT}:{}:{}:{status}",
        row.repo_id, row.commit_sha
    );
    // Mutant (`mutant_follow_digest_repeats_landed_commit`): every retry gets a new key.
    if bosun_mutant::mutant!("mutant_follow_digest_repeats_landed_commit") {
        use std::fmt::Write as _;
        let _ = write!(key, ":{token}");
    }
    let mut facts = BTreeMap::from([("status".to_owned(), status.to_owned())]);
    if let (Some(_), Some(started_ms)) = (outcome, row.started_ms) {
        let elapsed_s = at_ms.saturating_sub(started_ms) / 1000;
        facts.insert("elapsed_s".to_owned(), elapsed_s.to_string());
    }
    if outcome == Some(BatchCheckOutcome::TimedOut) {
        facts.insert("reason".to_owned(), "timed out".to_owned());
    }
    notify::queue(
        conn,
        &NewNotice {
            key,
            event: REPO_BATCH_RESULT.to_owned(),
            repo,
            item: None,
            facts,
            at_ms,
        },
    )
    .await
}

pub(crate) async fn remember(
    conn: &mut SqliteConnection,
    repo: &str,
    path: &str,
    commit: &BatchCheckCommit,
) -> Result<(), Error> {
    let sha = commit.as_str();
    sqlx::query!(
        "INSERT INTO batch_check_candidate (repo_id, commit_sha)
         SELECT id, ?3 FROM repo WHERE name = ?1 AND path = ?2
         ON CONFLICT (repo_id, commit_sha) DO NOTHING",
        repo,
        path,
        sha,
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub(crate) async fn admit(
    conn: &mut SqliteConnection,
    repo: &str,
    path: &str,
    at_ms: i64,
) -> Result<Option<(BatchCheckCommit, BatchCheckAttempt)>, Error> {
    let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
    let Some(selected) = eligible_landing(&mut tx, repo, path).await? else {
        tx.commit().await?;
        return Ok(None);
    };
    let token = sqlx::query_scalar!(
        "INSERT INTO batch_check_record (repo_id, commit_sha, token, state, queued_ms)
         VALUES (?1, ?2, hex(randomblob(16)), 'queued', ?3) RETURNING token",
        selected.repo_id,
        selected.commit_sha,
        at_ms,
    )
    .fetch_one(&mut *tx)
    .await?;
    skip_landings_before(&mut tx, selected.repo_id, selected.id).await?;
    tx.commit().await?;
    Ok(Some((
        BatchCheckCommit(selected.commit_sha),
        BatchCheckAttempt(token),
    )))
}

struct Candidate {
    id: i64,
    repo_id: i64,
    commit_sha: String,
}

async fn eligible_landing(
    conn: &mut SqliteConnection,
    repo: &str,
    path: &str,
) -> Result<Option<Candidate>, Error> {
    // Mutant (`mutant_next_batch_selects_oldest_landing`): choose the earliest eligible landing.
    let oldest = bosun_mutant::mutant!("mutant_next_batch_selects_oldest_landing");
    Ok(sqlx::query_as!(
        Candidate,
        r#"SELECT c.id AS "id!: i64", c.repo_id, c.commit_sha
           FROM repo r JOIN batch_check_candidate c ON c.repo_id = r.id
           WHERE r.name = ?1 AND r.path = ?2 AND NOT c.skipped
             AND NOT EXISTS (
                 SELECT 1 FROM batch_check_record b WHERE b.repo_id = r.id AND (
                     b.state IN ('queued', 'in_progress') OR
                     (b.commit_sha = c.commit_sha AND (?3 OR b.state <> 'interrupted'))
                 )
             )
           ORDER BY CASE WHEN ?4 THEN c.id END, c.id DESC LIMIT 1"#,
        repo,
        path,
        EXCLUDE_INTERRUPTED,
        oldest,
    )
    .fetch_optional(conn)
    .await?)
}

async fn skip_landings_before(
    conn: &mut SqliteConnection,
    repo_id: i64,
    fence: i64,
) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE batch_check_candidate AS c SET skipped = 1
         WHERE c.repo_id = ?1 AND c.id < ?2 AND NOT c.skipped AND NOT EXISTS (
             SELECT 1 FROM batch_check_record b
             WHERE b.repo_id = c.repo_id AND b.commit_sha = c.commit_sha
         )",
        repo_id,
        fence,
    )
    .execute(conn)
    .await?;
    Ok(())
}

impl Reader {
    /// A preflight before taking the build lease. The writer selects the actual
    /// landing at admission.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn has_pending_batch_check(&self, repo: &str, path: &str) -> Result<bool, Error> {
        let mut conn = self.pool.acquire().await?;
        Ok(eligible_landing(&mut conn, repo, path).await?.is_some())
    }

    /// The requested commit's latest attempt, and the latest attempt and latest successful
    /// commit of the repository in queue order. A late completion of older work cannot move
    /// that successful commit backwards. An unknown repo has no history.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn batch_checks(
        &self,
        repo: &str,
        commit: &BatchCheckCommit,
    ) -> Result<BatchCheckHistory, Error> {
        self.batch_check_history(repo, Some(commit)).await
    }

    /// The same history read when the current tip may be unavailable. Without a commit,
    /// the exact check is absent and the repository's latest attempt and pass still apply.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn batch_check_history(
        &self,
        repo: &str,
        commit: Option<&BatchCheckCommit>,
    ) -> Result<BatchCheckHistory, Error> {
        let mut conn = self.pool.acquire().await?;
        Self::read_batch_check_history(&mut conn, repo, commit).await
    }

    /// Read the history and whether the exact commit was skipped, from the same snapshot.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn batch_check_history_with_skip(
        &self,
        repo: &str,
        commit: Option<&BatchCheckCommit>,
    ) -> Result<(BatchCheckHistory, bool), Error> {
        let mut tx = self.pool.begin().await?;
        let history = Self::read_batch_check_history(&mut tx, repo, commit).await?;
        let skipped = if history.check.is_none()
            && let Some(commit) = commit
        {
            let sha = commit.as_str();
            sqlx::query_scalar!(
                r#"SELECT EXISTS(
                       SELECT 1 FROM repo r JOIN batch_check_candidate c ON c.repo_id = r.id
                       WHERE r.name = ?1 AND c.commit_sha = ?2 AND c.skipped
                   ) AS "skipped!: bool""#,
                repo,
                sha,
            )
            .fetch_one(&mut *tx)
            .await?
        } else {
            false
        };
        tx.commit().await?;
        Ok((history, skipped))
    }

    async fn read_batch_check_history(
        conn: &mut SqliteConnection,
        repo: &str,
        commit: Option<&BatchCheckCommit>,
    ) -> Result<BatchCheckHistory, Error> {
        let sha = commit.map(BatchCheckCommit::as_str);
        let rows = sqlx::query!(
            r#"WITH selected (kind, id) AS (
                   SELECT 0, (SELECT id FROM batch_check_record
                              WHERE repo_id = r.id AND commit_sha = ?2 ORDER BY id DESC LIMIT 1)
                   FROM repo r WHERE name = ?1
                   UNION ALL
                   SELECT 1, (SELECT id FROM batch_check_record
                              WHERE repo_id = r.id ORDER BY id DESC LIMIT 1)
                   FROM repo r WHERE name = ?1
                   UNION ALL
                   SELECT 2, (SELECT id FROM batch_check_record
                              WHERE repo_id = r.id AND state = 'passed' ORDER BY id DESC LIMIT 1)
                   FROM repo r WHERE name = ?1
               )
               SELECT s.kind AS "kind!: i64", b.commit_sha, b.state AS "state: BatchCheckState",
                      b.queued_ms, b.started_ms, b.ended_ms, b.diagnostic
               FROM selected s JOIN batch_check_record b ON b.id = s.id"#,
            repo,
            sha,
        )
        .fetch_all(conn)
        .await?;
        let mut history = BatchCheckHistory::default();
        for row in rows {
            let attempt = BatchCheckRow {
                commit: row.commit_sha,
                state: row.state,
                queued_ms: row.queued_ms,
                started_ms: row.started_ms,
                ended_ms: row.ended_ms,
                diagnostic: row.diagnostic,
            };
            match row.kind {
                0 => history.check = Some(attempt),
                1 => history.last_attempt = Some(attempt),
                _ => history.last_successful_commit = Some(attempt.commit),
            }
        }
        Ok(history)
    }
}
