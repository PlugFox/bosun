//! The dashboard's selected repository observations and queue pause commands.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CurrentBatchCheckState, Method as _, ReadyWaitReason as Reason, RepoOverview, method,
};
use bosun_core::ItemId;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    api,
    blockers::{observed_ready, ready_control_wait},
    control::{self, repo_pause_state},
    overview::now_ms,
    state::{Served, State},
};

pub(super) async fn change_pause(
    state: &State,
    operator: &str,
    params: Value,
    pause: bool,
) -> Result<Value, ErrorObject> {
    if pause {
        return api::call::<method::ProgressPause, _, _>(params, |p| {
            control::set_repo_pause(state, p, true)
        })
        .await;
    }
    // Mutant (`mutant_more_web_resume_defaults_to_all`): resume the whole identity
    // when the browser omitted its repository.
    if bosun_mutant::mutant!("mutant_more_web_resume_defaults_to_all")
        && params.get("repo").is_none()
        && let Some(object) = params.as_object()
    {
        let mut unscoped = object.clone();
        unscoped.insert("operator".to_owned(), Value::String(operator.to_owned()));
        return control::dispatch(state, method::ControlResume::NAME, Value::Object(unscoped))
            .await;
    }
    api::call::<method::ProgressResume, _, _>(params, |p| control::set_repo_pause(state, p, false))
        .await
}

pub(super) async fn overview(state: &State, mut params: Value) -> Result<Value, ErrorObject> {
    let wanted = match params
        .as_object_mut()
        .and_then(|object| object.remove("progress_repo"))
    {
        None | Some(Value::Null) => None,
        Some(Value::String(repo)) => Some(repo),
        _ => {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "Invalid progress repository",
            ));
        }
    };
    let p = api::params::<method::StatusOverview>(params)?;
    let served = state.identity(&p.identity)?;
    let repos = served.repos.snapshot();
    let overview = crate::overview::overview(state, served, &repos).await?;
    let mut result = api::result(&overview)?;
    if let Some(name) = wanted.as_deref()
        && let Some(repo) = overview.repos.iter().find(|repo| repo.repo == name)
        && let Some((_, config)) = repos.list.iter().find(|(repo, _)| repo == name)
    {
        let reader = served.store.reader();
        let model = match &repo.current {
            Some(current) if current.attempt > 0 => reader
                .observed_run_model(&ItemId::new(&current.item), current.attempt)
                .await
                .map_err(api::failed)?
                .filter(|model| !model.is_empty() && model.len() <= 256),
            _ => None,
        };
        let next_ready = if repo.slot.as_deref() == Some("waiting")
            && repo.current.is_none()
            && repo.hold.is_none()
            && repo.tripped.is_none()
        {
            state.control.slots().waiting_card(&p.identity, &repo.repo)
        } else {
            None
        };
        let recent_verifications = reader
            .recent_verdicts(name, &config.key)
            .await
            .map_err(api::failed)?
            .into_iter()
            .map(|verdict| {
                json!({
                    "item": verdict.item.to_string(),
                    "attempt": verdict.attempt,
                    "run": verdict.run,
                    "result": crate::events::run_result_name(verdict.result),
                    "ended_ms": verdict.ended_ms,
                    "duration_ms": verdict.duration_ms,
                })
            })
            .collect::<Vec<_>>();
        let batch = crate::overview::observed_batch_check(served, &repos, name).await?;
        let (ready_wait, control) = ready_wait(state, served, repo).await;
        result["progress"] = json!({
            "repo": repo.repo, "model": model, "next_ready": next_ready,
            "ready_wait": ready_wait,
            "queue_control": repo_pause_state(control),
            "recent_verifications": recent_verifications,
            "batch_verification": {
                "enabled": batch.state != CurrentBatchCheckState::Disabled,
                "current_commit": batch.current_commit,
                "check": batch.check,
                "last_attempt": batch.last_attempt,
                "last_successful_commit": batch.last_successful_commit,
            },
        });
    }
    Ok(result)
}

#[derive(Serialize)]
struct ReadyWait {
    reason: Reason,
    candidate: Option<u64>,
    dependencies: Vec<u64>,
    valid_for_ms: Option<u64>,
}

impl ReadyWait {
    fn reason(reason: Reason) -> Self {
        Self {
            reason,
            candidate: None,
            dependencies: Vec::new(),
            valid_for_ms: None,
        }
    }
}

async fn ready_wait(
    state: &State,
    served: &Served,
    repo: &RepoOverview,
) -> (ReadyWait, bosun_api::ControlStatus) {
    let name = &repo.repo;
    let board_revision = if repo.queue == "board" {
        served
            .store
            .reader()
            .ready_board_revision(name)
            .await
            .map(Some)
    } else {
        Ok(None)
    };
    let control_revision = state.control.revision();
    let control = state
        .control
        .status(&served.name, std::slice::from_ref(name), now_ms());
    (
        ready_wait_at(
            state,
            served,
            repo,
            &control,
            &board_revision,
            control_revision,
        ),
        control,
    )
}

fn ready_wait_at(
    state: &State,
    served: &Served,
    repo: &RepoOverview,
    control: &bosun_api::ControlStatus,
    board_revision: &Result<Option<i64>, bosun_store::Error>,
    control_revision: u64,
) -> ReadyWait {
    let name = &repo.repo;
    if let Some(reason) = ready_control_wait(control) {
        return ReadyWait::reason(reason);
    }
    if repo.current.is_some() {
        return ReadyWait::reason(Reason::Active);
    }
    let &Ok(board_revision) = board_revision else {
        return ReadyWait::reason(Reason::Unavailable);
    };
    let (poll, remaining) =
        match observed_ready(state, served, name, board_revision, control_revision) {
            Ok(observation) => observation,
            Err(reason) => return ReadyWait::reason(reason),
        };
    let (reason, candidate) = match poll.candidate {
        Some(card) => {
            match poll.candidate_wait(state, served, name, card) {
                // Mutant (`mutant_expand_wait_hides_later_claimable`): report only the earlier
                // dependency wait even after the later candidate has a slot available.
                Some(Reason::NextTick)
                    if !poll.dependencies.is_empty()
                        && bosun_mutant::mutant!("mutant_expand_wait_hides_later_claimable") =>
                {
                    (Reason::Dependencies, None)
                }
                Some(reason) => (reason, Some(card)),
                None => return ReadyWait::reason(Reason::Stale),
            }
        }
        None if !poll.dependencies.is_empty() => (Reason::Dependencies, None),
        None => (Reason::NoCandidate, None),
    };
    ReadyWait {
        reason,
        candidate,
        dependencies: poll.dependencies,
        valid_for_ms: Some(remaining),
    }
}
