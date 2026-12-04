//! A bounded read of one item's timing and verification observations from a single snapshot.

use bosun_core::{AttemptState, ItemId, RunResult};
use sqlx::SqliteConnection;

use super::{codec, read::number};
use crate::{Error, Reader, error::from_db};

#[derive(Debug)]
pub struct AttemptTimelineRow {
    pub attempt: u32,
    pub started_ms: i64,
    pub state: AttemptState,
    pub active: bool,
    pub parked: bool,
    pub current_run: u32,
    pub resource_wait_ms: Option<u64>,
    pub steps: Vec<TimelineStep>,
    pub verdicts: Vec<TimelineVerdictRow>,
}

#[derive(Debug)]
pub struct TimelineStep {
    pub name: String,
    pub nested: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug)]
pub struct TimelineVerdictRow {
    pub run: u32,
    pub result: Option<RunResult>,
    pub duration_ms: Option<u64>,
    pub has_child: bool,
}

impl Reader {
    /// Read the latest attempts for an exact item in the selected repository. Verdict rows are
    /// newest first within each attempt. The limits bound both queries and the returned rows.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn attempt_timeline(
        &self,
        name: &str,
        path: &str,
        item: &ItemId,
        lease_holder: &str,
        attempt_limit: u32,
        verdict_limit: u32,
    ) -> Result<Vec<AttemptTimelineRow>, Error> {
        let mut tx = self.pool.begin().await?;
        let attempts = sqlx::query!(
            r#"SELECT a.id AS "id!: i64", a.number, a.started_ms, a.ended_ms, a.state, a.run,
                      i.id AS "item_id!: i64", i.state AS item_state, i.attempt_number, i.updated_ms
               FROM item i
               JOIN repo r ON r.id = i.repo_id
               JOIN attempt a ON a.item_id = i.id
               WHERE i.item_key = ? AND (r.name = ? OR (r.name IS NULL AND r.path = ?))
               ORDER BY a.number DESC LIMIT ?"#,
            item.0,
            name,
            path,
            attempt_limit,
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut timeline = Vec::with_capacity(attempts.len());
        for a in attempts {
            let steps = sqlx::query!(
                r#"SELECT step, nested AS "nested!: bool", elapsed_ms FROM attempt_step
                   WHERE attempt_id = ? AND step IN ('session', 'parked', 'verdict')"#,
                a.id,
            )
            .fetch_all(&mut *tx)
            .await?;
            let verdicts = sqlx::query!(
                r#"SELECT run, result, duration_ms, (pid IS NOT NULL) AS "has_child!: bool"
                   FROM verdict_run WHERE attempt_id = ? ORDER BY run DESC LIMIT ?"#,
                a.id,
                verdict_limit,
            )
            .fetch_all(&mut *tx)
            .await?;
            let current = a.attempt_number == Some(a.number);
            let active = current
                && matches!(
                    a.item_state.as_str(),
                    "claimed" | "running" | "parked" | "verifying" | "landing"
                );
            // The item can wait for a lease after the first pass, while landing.
            let latest_grant = if active {
                Some(i64::MAX)
            } else if current {
                Some(a.updated_ms)
            } else {
                a.ended_ms
            };
            let resource_wait_ms = observed_resource_wait(
                &mut tx,
                lease_holder,
                a.item_id,
                a.started_ms,
                latest_grant,
            )
            .await?;
            timeline.push(AttemptTimelineRow {
                attempt: number(a.number, "attempt number")?,
                started_ms: a.started_ms,
                state: codec::parse_attempt_state(&a.state)?,
                current_run: number(a.run, "verdict run number")?,
                active,
                parked: current && a.item_state == "parked",
                resource_wait_ms,
                steps: steps
                    .into_iter()
                    .map(|step| {
                        Ok(TimelineStep {
                            name: step.step,
                            nested: step.nested,
                            elapsed_ms: from_db(step.elapsed_ms, "step elapsed time")?,
                        })
                    })
                    .collect::<Result<_, Error>>()?,
                verdicts: verdicts
                    .into_iter()
                    .map(|verdict| {
                        Ok(TimelineVerdictRow {
                            run: number(verdict.run, "verdict run number")?,
                            result: verdict
                                .result
                                .as_deref()
                                .map(codec::parse_run_result)
                                .transpose()?,
                            duration_ms: verdict
                                .duration_ms
                                .map(|ms| from_db(ms, "verdict duration"))
                                .transpose()?,
                            has_child: verdict.has_child,
                        })
                    })
                    .collect::<Result<_, Error>>()?,
            });
        }
        tx.commit().await?;
        Ok(timeline)
    }
}

/// Attribute grants inside the recorded attempt range. An all-or-nothing request can write
/// several resource rows with the same interval.
async fn observed_resource_wait(
    conn: &mut SqliteConnection,
    lease_holder: &str,
    item_id: i64,
    started_ms: i64,
    latest_grant: Option<i64>,
) -> Result<Option<u64>, Error> {
    sqlx::query_scalar!(
        r#"SELECT sum(granted_ms - filed_ms) AS "wait_ms?: i64"
           FROM (
               SELECT DISTINCT filed_ms, granted_ms FROM lease_wait
               WHERE holder = ? AND item_id = ? AND filed_ms >= ?
                 AND granted_ms >= filed_ms AND granted_ms <= ?
           )"#,
        lease_holder,
        item_id,
        started_ms,
        latest_grant,
    )
    .fetch_one(conn)
    .await?
    .map(|ms| from_db(ms, "resource wait time"))
    .transpose()
}
