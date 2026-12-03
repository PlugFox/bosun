//! What the report reads of the loop's tables (#72): each item's history, and the commits of
//! the runs' commit ranges. Every number the report prints is computed by the caller
//! (`bosun-heat`).

use bosun_core::{Commit, ItemId, PriceTable};
use sqlx::SqliteConnection;

use super::read::{
    AgentCallRow, AttemptRow, AttemptTimingRow, DenialRow, RunRow, StoredItem, TransitionRow,
    VerdictRow,
};
use crate::error::{Error, from_db};
use crate::read::Reader;
use crate::report::UsageRow;

/// One item and everything recorded of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemHistory {
    pub item: StoredItem,
    /// The park reason, outcome or needs-you reason of its state, as stored (the names of the
    /// `item` table).
    pub detail: Option<String>,
    /// By number.
    pub attempts: Vec<AttemptRow>,
    /// The wall time and step sums of timed attempts, by attempt number.
    pub timings: Vec<AttemptTimingRow>,
    /// Every session bosun spawned for it, in order.
    pub runs: Vec<RunRow>,
    /// Its arrows, in order.
    pub transitions: Vec<TransitionRow>,
    /// Attempt number and test name, in order.
    pub flaky_tests: Vec<(u32, String)>,
    /// The agent's calls, refused ones too, in order.
    pub agent_calls: Vec<AgentCallRow>,
    /// The tool calls refused during its attempts, by attempt, session and position.
    pub denials: Vec<DenialRow>,
    /// Its verdict runs, by attempt and run.
    pub verdicts: Vec<VerdictRow>,
}

/// A stored commit that a session's commit range lists ([`crate::Write::RunCommits`]): the
/// session that made it and the session's attempt and item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommitRow {
    /// The repository's path key.
    pub repo: String,
    pub commit: Commit,
    pub item: ItemId,
    pub attempt: u32,
    /// The session's number.
    pub spawn: u32,
    pub provider: String,
    /// The session's provider session id.
    pub session_key: String,
}

/// The measured work and recorded usage of one successful completion.
#[derive(Debug, sqlx::FromRow)]
pub struct CompletionSample {
    pub item: String,
    pub repo: String,
    pub completed_ms: i64,
    pub attempts: i64,
    pub queue_ms: Option<i64>,
    pub agent_ms: Option<i64>,
    pub checks_ms: Option<i64>,
    pub tokens: Option<i64>,
}

/// A spawn attributed to a successful completion, with its accepted attempt's snapshot.
#[derive(Debug, sqlx::FromRow)]
pub struct CompletionRun {
    pub item: String,
    pub repo: String,
    pub completed_ms: i64,
    pub accepted_attempt: i64,
    pub snapshot_body: Option<String>,
    pub attempt: i64,
    pub attempt_ended_ms: Option<i64>,
    pub provider: String,
    pub session: String,
    #[sqlx(flatten)]
    pub profile: RunProfile,
    /// A known file for this session has unread bytes or parser-reported unbilled usage.
    pub transcript_incomplete: bool,
}

/// Profile details saved with the run's attempt and claim snapshot.
#[derive(Debug, Default, sqlx::FromRow)]
pub struct RunProfile {
    pub contract_json: Option<String>,
    pub preset: Option<String>,
    pub effort: Option<String>,
    pub run_ended_ms: Option<i64>,
}

/// A completed verdict and the last run of its attempt at the time it started, if any.
#[derive(Debug, sqlx::FromRow)]
pub struct DeliveryVerdict {
    pub item: String,
    pub repo: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub passed: bool,
    pub provider: Option<String>,
    pub session: Option<String>,
    #[sqlx(flatten)]
    pub profile: RunProfile,
}

/// The two delivery cohorts, and stored usage and prices from the same read snapshot.
#[derive(Debug)]
pub struct DeliveryRows {
    pub completions: Vec<CompletionSample>,
    pub runs: Vec<CompletionRun>,
    /// Sorted by card, completion timestamp and verdict run number. Includes later verdicts in
    /// the window for the cards whose first completed verdict is in the window.
    pub verdicts: Vec<DeliveryVerdict>,
    pub table: PriceTable,
    pub usage: Vec<UsageRow>,
}

// Both delivery reads use the same completion and attempt boundaries.
macro_rules! completion_cohort {
    () => {
        "WITH latest AS (
            SELECT t.item_id, MAX(t.seq) AS seq
            FROM transition t JOIN item i ON i.id = t.item_id
            JOIN repo r ON r.id = i.repo_id
            WHERE t.to_state = 'done' AND t.from_state <> 'done'
              AND t.to_detail IN ('pass', 'flaky') AND t.ts_ms >= ? AND t.ts_ms < ?
              AND (? IS NULL OR r.path = ?)
            GROUP BY t.item_id
        ), cohort AS (
            SELECT t.item_id, t.attempt, t.ts_ms, t.seq
            FROM latest l JOIN transition t ON t.item_id = l.item_id AND t.seq = l.seq
        ), attempts AS (
            SELECT a.id, a.item_id, a.number, a.ended_ms, a.snapshot_id, a.preset, a.effort
            FROM attempt a JOIN cohort c ON c.item_id = a.item_id
            WHERE a.number <= c.attempt AND a.started_ms <= c.ts_ms
        )"
    };
}

impl Reader {
    /// Successful Done transitions in `[from_ms, to_ms)` for the selected repository.
    /// An item contributes once, at its last successful transition in the window.
    /// Samples are ordered by the transition timestamp.
    ///
    /// # Errors
    ///
    /// The database could not return the samples.
    pub async fn completion_samples(
        &self,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<Vec<CompletionSample>, Error> {
        let mut conn = self.pool.acquire().await?;
        Self::completion_samples_in(&mut conn, from_ms, to_ms, repo).await
    }

    async fn completion_samples_in(
        conn: &mut SqliteConnection,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<Vec<CompletionSample>, Error> {
        Ok(sqlx::query_as(concat!(
            completion_cohort!(),
            ", timing AS (
                SELECT a.item_id, COUNT(DISTINCT a.id) AS attempts,
                    SUM(s.elapsed_ms) FILTER (WHERE s.step = 'session') AS agent_ms,
                    SUM(s.elapsed_ms) FILTER (WHERE s.step IN ('base verdict', 'verdict')) AS checks_ms
                FROM attempts a LEFT JOIN attempt_step s ON s.attempt_id = a.id AND s.nested = 0
                GROUP BY a.item_id
            ), transcripts AS (
                SELECT DISTINCT a.item_id, r.provider, COALESCE(r.provider_session, r.session_key) AS key
                FROM attempts a JOIN run r ON r.attempt_id = a.id
            ), usage AS (
                SELECT x.item_id, SUM(m.input_tokens + m.cache_write_5m_tokens +
                    m.cache_write_1h_tokens + m.cache_read_tokens + m.output_tokens) AS tokens
                FROM transcripts x JOIN cohort c ON c.item_id = x.item_id
                JOIN session s ON s.provider = x.provider AND s.session_key = x.key
                JOIN message m ON m.session_id = s.id AND m.ts_ms <= c.ts_ms
                GROUP BY x.item_id
            )
            SELECT i.item_key AS item, repo.path AS repo, c.ts_ms AS completed_ms,
                COALESCE(t.attempts, 0) AS attempts,
                claim.ts_ms - (
                    SELECT MAX(ready_ms) FROM (
                        SELECT ready.ts_ms AS ready_ms FROM transition ready
                        WHERE ready.item_id = c.item_id AND ready.to_state = 'ready'
                          AND ready.seq < claim.seq AND ready.ts_ms <= claim.ts_ms
                        UNION ALL
                        SELECT ready.at_ms FROM card_event ready
                        WHERE ready.card_id = card.id AND ready.actor <> 'import'
                          AND ready.at_ms <= claim.ts_ms
                          AND (
                              (ready.kind = 'created' AND ready.detail_json ->> 'column' = 'ready')
                              OR (ready.kind = 'moved' AND ready.detail_json ->> 'to' = 'ready')
                          )
                    )
                ) AS queue_ms,
                t.agent_ms, t.checks_ms, u.tokens
            FROM cohort c JOIN item i ON i.id = c.item_id
            JOIN repo ON repo.id = i.repo_id
            LEFT JOIN card ON card.id = CAST(substr(i.item_key, instr(i.item_key, '#') + 1) AS INTEGER)
                AND i.item_key = card.repo || '#' || card.id
            LEFT JOIN transition claim ON claim.item_id = c.item_id AND claim.seq = (
                SELECT MIN(first.seq) FROM transition first WHERE first.item_id = c.item_id
                  AND first.to_state = 'claimed' AND first.seq <= c.seq
            )
            LEFT JOIN timing t ON t.item_id = c.item_id
            LEFT JOIN usage u ON u.item_id = c.item_id
            ORDER BY c.ts_ms"
        ))
        .bind(from_ms)
        .bind(to_ms)
        .bind(repo)
        .bind(repo)
        .fetch_all(conn)
        .await?)
    }

    /// Spawn attribution by item and spawn, the corresponding transcript messages oldest first,
    /// and their prices. All rows for the delivery cohort come from one read snapshot.
    ///
    /// # Errors
    ///
    /// The database could not return the rows.
    pub async fn completion_usage(
        &self,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<Option<(Vec<CompletionRun>, PriceTable, Vec<UsageRow>)>, Error> {
        let mut conn = self.pool.acquire().await?;
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        let runs = Self::completion_runs_in(&mut tx, from_ms, to_ms, repo).await?;
        if runs.is_empty() {
            tx.commit().await?;
            return Ok(None);
        }
        let sessions: Vec<_> = runs
            .iter()
            .map(|run| (run.provider.clone(), run.session.clone()))
            .collect();
        let (table, rows) = Self::session_usage_in(&mut tx, &sessions).await?;
        tx.commit().await?;
        Ok(Some((runs, table, rows)))
    }

    async fn completion_runs_in(
        conn: &mut SqliteConnection,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<Vec<CompletionRun>, Error> {
        Ok(sqlx::query_as(concat!(
            completion_cohort!(),
            ", runs AS (
                SELECT a.item_id, a.number, a.ended_ms, r.spawn, r.provider,
                    a.preset, a.effort, a.snapshot_id, r.ended_ms AS run_ended_ms,
                    coalesce(r.provider_session, r.session_key) AS session
                FROM attempts a JOIN run r ON r.attempt_id = a.id
                JOIN cohort c ON c.item_id = a.item_id
                WHERE r.started_ms <= c.ts_ms
            )
            SELECT i.item_key AS item, repo.path AS repo, c.ts_ms AS completed_ms,
                c.attempt AS accepted_attempt, s.body AS snapshot_body,
                r.number AS attempt, r.ended_ms AS attempt_ended_ms, r.provider, r.session,
                settings.contract_json, r.preset, r.effort, r.run_ended_ms,
                EXISTS (
                    SELECT 1 FROM session w JOIN message m ON m.session_id = w.id
                    JOIN source_file f ON f.id = m.source_file_id
                    WHERE w.provider = r.provider AND w.session_key = r.session
                      AND m.ts_ms <= c.ts_ms AND (f.parsed_offset < f.size OR f.unbilled_lines > 0)
                ) AS transcript_incomplete
            FROM cohort c JOIN item i ON i.id = c.item_id
            JOIN repo ON repo.id = i.repo_id
            JOIN attempt accepted ON accepted.item_id = c.item_id AND accepted.number = c.attempt
            LEFT JOIN snapshot s ON s.id = accepted.snapshot_id
            JOIN runs r ON r.item_id = c.item_id
            LEFT JOIN snapshot settings ON settings.id = r.snapshot_id
            ORDER BY i.item_key, r.spawn"
        ))
        .bind(from_ms)
        .bind(to_ms)
        .bind(repo)
        .bind(repo)
        .fetch_all(conn)
        .await?)
    }

    /// Read verified completions and verdicts for cards whose earliest finished verdict lies
    /// in `[from_ms, to_ms)`, independently of when their attempts started or if they landed.
    ///
    /// # Errors
    ///
    /// The database could not return the rows.
    pub async fn delivery_rows(
        &self,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<DeliveryRows, Error> {
        let mut conn = self.pool.acquire().await?;
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        let completions = Self::completion_samples_in(&mut tx, from_ms, to_ms, repo).await?;
        let runs = Self::completion_runs_in(&mut tx, from_ms, to_ms, repo).await?;
        let verdicts: Vec<DeliveryVerdict> = sqlx::query_as(
            "SELECT i.item_key AS item, repo.path AS repo, v.started_ms, v.ended_ms,
                v.result = 'pass' AS passed, r.provider,
                coalesce(r.provider_session, r.session_key) AS session,
                s.contract_json, a.preset, a.effort, r.ended_ms AS run_ended_ms
            FROM verdict_run v JOIN attempt a ON a.id = v.attempt_id
            JOIN item i ON i.id = a.item_id JOIN repo ON repo.id = i.repo_id
            LEFT JOIN snapshot s ON s.id = a.snapshot_id
            LEFT JOIN run r ON r.id = (
                SELECT last.id FROM run last
                WHERE last.attempt_id = a.id AND last.started_ms <= v.started_ms
                ORDER BY last.spawn DESC LIMIT 1
            )
            WHERE v.ended_ms >= ? AND v.ended_ms < ? AND v.result IS NOT NULL
                AND (? IS NULL OR repo.path = ?)
                AND NOT EXISTS (
                    SELECT 1 FROM attempt earlier JOIN verdict_run old ON old.attempt_id = earlier.id
                    WHERE earlier.item_id = a.item_id AND old.ended_ms < ? AND old.result IS NOT NULL
                )
            ORDER BY i.item_key, v.ended_ms, v.run",
        )
        .bind(from_ms)
        .bind(to_ms)
        .bind(repo)
        .bind(repo)
        .bind(from_ms)
        .fetch_all(&mut *tx)
        .await?;
        let sessions: Vec<_> = runs
            .iter()
            .map(|run| (run.provider.clone(), run.session.clone()))
            .chain(
                verdicts
                    .iter()
                    .filter_map(|row| Some((row.provider.clone()?, row.session.clone()?))),
            )
            .collect();
        let (table, usage) = Self::session_usage_in(&mut tx, &sessions).await?;
        tx.commit().await?;
        Ok(DeliveryRows {
            completions,
            runs,
            verdicts,
            table,
            usage,
        })
    }

    /// The history of every item with a transition at `from_ms <= ts < to_ms`, by item id.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn item_histories(
        &self,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<ItemHistory>, Error> {
        let rows = sqlx::query!(
            r#"SELECT i.item_key,
                      coalesce(i.park_reason, i.outcome, i.reason) AS "detail?: String"
               FROM item i
               WHERE EXISTS (SELECT 1 FROM transition t
                             WHERE t.item_id = i.id AND t.ts_ms >= ? AND t.ts_ms < ?)
               ORDER BY i.item_key"#,
            from_ms,
            to_ms,
        )
        .fetch_all(&self.pool)
        .await?;
        self.read_histories(rows.into_iter().map(|row| (row.item_key, row.detail)))
            .await
    }

    /// The history of every item with an attempt that started at `from_ms <= ts < to_ms`, by
    /// item id, optionally restricted to a repository path key.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn item_histories_by_attempt_start(
        &self,
        from_ms: i64,
        to_ms: i64,
        repo: Option<&str>,
    ) -> Result<Vec<ItemHistory>, Error> {
        let rows = sqlx::query!(
            r#"SELECT i.item_key,
                      coalesce(i.park_reason, i.outcome, i.reason) AS "detail?: String"
               FROM item i
               JOIN repo r ON r.id = i.repo_id
               WHERE (? IS NULL OR r.path = ?)
                 AND EXISTS (SELECT 1 FROM attempt a WHERE a.item_id = i.id
                             AND a.started_ms >= ? AND a.started_ms < ?)
               ORDER BY i.item_key"#,
            repo,
            repo,
            from_ms,
            to_ms,
        )
        .fetch_all(&self.pool)
        .await?;
        self.read_histories(rows.into_iter().map(|row| (row.item_key, row.detail)))
            .await
    }

    async fn read_histories(
        &self,
        rows: impl ExactSizeIterator<Item = (String, Option<String>)>,
    ) -> Result<Vec<ItemHistory>, Error> {
        let mut out = Vec::with_capacity(rows.len());
        for (key, detail) in rows {
            let id = ItemId::new(key);
            let Some(item) = self.item(&id).await? else {
                continue;
            };
            out.push(ItemHistory {
                item,
                detail,
                attempts: self.attempts(&id).await?,
                timings: self.attempt_timings(&id).await?,
                runs: self.runs(&id).await?,
                transitions: self.transitions(&id).await?,
                flaky_tests: self.flaky_tests(&id).await?,
                agent_calls: self.agent_calls(&id).await?,
                denials: self.denials(&id).await?,
                verdicts: self.verdict_runs(&id).await?,
            });
        }
        Ok(out)
    }

    /// The stored commits with `from_ms <= ts < to_ms` that a session's commit range lists,
    /// oldest first (then by repository and sha), each with its session.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn run_commits(&self, from_ms: i64, to_ms: i64) -> Result<Vec<RunCommitRow>, Error> {
        let rows = sqlx::query!(
            r#"SELECT r.path AS repo, c.sha, c.ts_ms, c.author, c.lines_added, c.lines_removed,
                      c.trailers_json, i.item_key, a.number, run.spawn, run.provider,
                      run.session_key
               FROM "commit" c
               JOIN repo r ON r.id = c.repo_id
               JOIN run_commit rc ON rc.repo_id = c.repo_id AND rc.sha = c.sha
               JOIN run ON run.id = rc.run_id
               JOIN attempt a ON a.id = run.attempt_id
               JOIN item i ON i.id = a.item_id
               WHERE c.ts_ms >= ? AND c.ts_ms < ?
               ORDER BY c.ts_ms, r.path, c.sha"#,
            from_ms,
            to_ms,
        )
        .fetch_all(&self.pool)
        .await?;
        let number = |value: i64, what: &str| {
            u32::try_from(value)
                .map_err(|_| Error::Corrupt(format!("{what} out of range: {value}")))
        };
        rows.into_iter()
            .map(|row| {
                let trailers = serde_json::from_str(&row.trailers_json)
                    .map_err(|e| Error::Corrupt(format!("trailers of commit {}: {e}", row.sha)))?;
                Ok(RunCommitRow {
                    repo: row.repo,
                    commit: Commit {
                        sha: row.sha,
                        ts_ms: row.ts_ms,
                        author: row.author,
                        lines_added: from_db(row.lines_added, "lines added")?,
                        lines_removed: from_db(row.lines_removed, "lines removed")?,
                        trailers,
                    },
                    item: ItemId::new(row.item_key),
                    attempt: number(row.number, "attempt number")?,
                    spawn: number(row.spawn, "spawn number")?,
                    provider: row.provider,
                    session_key: row.session_key,
                })
            })
            .collect()
    }
}
