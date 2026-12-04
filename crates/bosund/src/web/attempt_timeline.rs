//! Safe timing and outcome projection for the Progress card dialog.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    AttemptTimeline, AttemptTimelineEntry, TimelineAttemptState as Status, TimelineVerification,
    TimelineVerificationResult as Verification, method,
};
use bosun_core::{AttemptState, ItemId, RunResult};
use bosun_store::{AttemptTimelineRow, TimelineVerdictRow};
use serde_json::Value;

use crate::{api, board, executor::timing::Step, leases::Holder, state::State};

const ATTEMPT_LIMIT: u32 = 20;
const VERIFICATION_LIMIT: u32 = 10;

pub(super) async fn get(state: &State, params: Value) -> Result<Value, ErrorObject> {
    api::call::<method::CardAttemptTimeline, _, _>(params, |p| async move {
        if p.card == 0 {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "Invalid card number",
            ));
        }
        let served = state.identity(&p.identity)?;
        let snapshot = served.repos.snapshot();
        let (_, repo) = snapshot
            .list
            .iter()
            .find(|(name, _)| name == &p.repo)
            .ok_or_else(|| ErrorObject::new(code::INVALID_PARAMS, "Unknown repository"))?;
        let item = ItemId::new(board::item_id(&p.repo, p.card));
        let holder = Holder::Item(item.clone()).label();
        let rows = served
            .store
            .reader()
            .attempt_timeline(
                &p.repo,
                &repo.key,
                &item,
                &holder,
                ATTEMPT_LIMIT + 1,
                VERIFICATION_LIMIT + 1,
            )
            .await
            .map_err(api::failed)?;
        Ok(AttemptTimeline {
            identity: p.identity,
            repo: p.repo,
            card: p.card,
            older_attempts: rows.len() > ATTEMPT_LIMIT as usize,
            attempts: rows
                .iter()
                .take(ATTEMPT_LIMIT as usize)
                .map(project_attempt)
                .collect(),
        })
    })
    .await
}

fn project_attempt(row: &AttemptTimelineRow) -> AttemptTimelineEntry {
    let time = |name: Step| {
        row.steps
            .iter()
            // Mutant (`mutant_more_timeline_sums_nested_steps`): add nested steps to their outer time.
            .filter(|step| {
                step.name == name.name()
                    && (!step.nested
                        || bosun_mutant::mutant!("mutant_more_timeline_sums_nested_steps"))
            })
            .map(|step| step.elapsed_ms)
            .reduce(u64::saturating_add)
    };
    let current_verdict = row.verdicts.first().filter(|v| v.run == row.current_run);
    let state = match row.state {
        // A killed check can advance the attempt machine without recording a check result.
        AttemptState::Fail | AttemptState::Timeout
            if current_verdict.is_some_and(|verdict| verdict.result.is_none()) =>
        {
            Status::Stopped
        }
        AttemptState::Pass => Status::Passed,
        AttemptState::Flaky => Status::PassedOnRepeat,
        AttemptState::Fail => Status::Failed,
        AttemptState::Timeout => Status::TimedOut,
        _ if row.parked => Status::Waiting,
        _ if !row.active => Status::Stopped,
        AttemptState::Spawned => Status::Running,
        // Mutant (`mutant_more_timeline_labels_pending_as_passed`): show an unfinished attempt as passed.
        _ if bosun_mutant::mutant!("mutant_more_timeline_labels_pending_as_passed") => {
            Status::Passed
        }
        _ => Status::Pending,
    };
    let mut verifications: Vec<_> = row
        .verdicts
        .iter()
        .take(VERIFICATION_LIMIT as usize)
        .map(|verdict| project_verdict(row, verdict))
        .collect();
    verifications.reverse();
    AttemptTimelineEntry {
        attempt: row.attempt,
        started_ms: row.started_ms,
        state,
        session_ms: time(Step::Session),
        resource_wait_ms: row.resource_wait_ms,
        parked_ms: time(Step::Parked),
        verdict_ms: time(Step::Verdict),
        verifications,
        older_verifications: row.verdicts.len() > VERIFICATION_LIMIT as usize,
    }
}

fn project_verdict(
    attempt: &AttemptTimelineRow,
    verdict: &TimelineVerdictRow,
) -> TimelineVerification {
    let result = match verdict.result {
        Some(RunResult::Pass) => Verification::Pass,
        Some(RunResult::Fail) => Verification::Fail,
        Some(RunResult::Timeout) => Verification::Timeout,
        Some(RunResult::Unready) => Verification::Unready,
        None if attempt.active
            && !attempt.parked
            && verdict.run == attempt.current_run
            && verdict.has_child =>
        {
            Verification::Pending
        }
        None => Verification::Incomplete,
    };
    TimelineVerification {
        run: verdict.run,
        result,
        duration_ms: verdict.duration_ms,
    }
}
