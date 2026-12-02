//! What the report reads of the loop's tables (#72): each item's history, and the commits of
//! the runs' commit ranges. Every number the report prints is computed by the caller
//! (`bosun-heat`).

use bosun_core::{Commit, ItemId};

use super::read::{
    AgentCallRow, AttemptRow, AttemptTimingRow, DenialRow, RunRow, StoredItem, TransitionRow,
    VerdictRow,
};
use crate::error::{Error, from_db};
use crate::read::Reader;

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
    pub completed_ms: i64,
    pub attempts: i64,
    pub queue_ms: Option<i64>,
    pub agent_ms: Option<i64>,
    pub checks_ms: Option<i64>,
    pub tokens: Option<i64>,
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
        Ok(sqlx::query_as(
            "WITH latest AS (
                SELECT t.item_id, MAX(t.seq) AS seq
                FROM transition t JOIN item i ON i.id = t.item_id
                JOIN repo r ON r.id = i.repo_id
                WHERE t.to_state = 'done' AND t.from_state <> 'done'
                  AND t.to_detail IN ('pass', 'flaky') AND t.ts_ms >= ? AND t.ts_ms < ?
                  AND (? IS NULL OR r.path = ?)
                GROUP BY t.item_id
            ), cohort AS (
                SELECT t.item_id, t.attempt, t.ts_ms,
                    (SELECT MIN(c.seq) FROM transition c WHERE c.item_id = t.item_id
                       AND c.to_state = 'claimed' AND c.seq <= t.seq) AS claim_seq
                FROM latest l JOIN transition t ON t.item_id = l.item_id AND t.seq = l.seq
            ), attempts AS (
                SELECT a.id, a.item_id FROM attempt a JOIN cohort c ON c.item_id = a.item_id
                WHERE a.number <= c.attempt AND a.started_ms <= c.ts_ms
            ), timing AS (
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
            SELECT c.ts_ms AS completed_ms, COALESCE(t.attempts, 0) AS attempts,
                claim.ts_ms - (
                    SELECT MAX(ready_ms) FROM (
                        SELECT ready.ts_ms AS ready_ms FROM transition ready
                        WHERE ready.item_id = c.item_id AND ready.to_state = 'ready'
                          AND ready.seq < c.claim_seq AND ready.ts_ms <= claim.ts_ms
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
            LEFT JOIN card ON card.id = CAST(substr(i.item_key, instr(i.item_key, '#') + 1) AS INTEGER)
                AND i.item_key = card.repo || '#' || card.id
            LEFT JOIN transition claim ON claim.item_id = c.item_id AND claim.seq = c.claim_seq
            LEFT JOIN timing t ON t.item_id = c.item_id
            LEFT JOIN usage u ON u.item_id = c.item_id
            ORDER BY c.ts_ms",
        )
        .bind(from_ms)
        .bind(to_ms)
        .bind(repo)
        .bind(repo)
        .fetch_all(&self.pool)
        .await?)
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
