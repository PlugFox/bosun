//! Extra observations for one repository on the dashboard's `status.overview` read.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CurrentBatchCheckState, RepoOverview, method};
use bosun_core::ItemId;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    api,
    blockers::ReadyObservation,
    overview::now_ms,
    state::{Served, State},
};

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
        let ready_wait = ready_wait(state, served, repo).await;
        result["progress"] = json!({
            "repo": repo.repo, "model": model, "next_ready": next_ready,
            "ready_wait": ready_wait,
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
#[serde(rename_all = "snake_case")]
enum Reason {
    ManualPause,
    Hold,
    Active,
    Slot,
    Dependencies,
    NextTick,
    NoCandidate,
    Stale,
    Unavailable,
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

async fn ready_wait(state: &State, served: &Served, repo: &RepoOverview) -> ReadyWait {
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
    let held = &control.repos[0];
    if control.killed {
        return ReadyWait::reason(Reason::Hold);
    }
    if control.paused || held.paused {
        // Mutant (`mutant_expand_wait_labels_paused_as_claimable`): call a manual pause eligible.
        return ReadyWait::reason(
            if bosun_mutant::mutant!("mutant_expand_wait_labels_paused_as_claimable") {
                Reason::NextTick
            } else {
                Reason::ManualPause
            },
        );
    }
    if held.hold.is_some() || held.tripped.is_some() {
        return ReadyWait::reason(Reason::Hold);
    }
    if repo.current.is_some() {
        return ReadyWait::reason(Reason::Active);
    }
    let Ok(board_revision) = board_revision else {
        return ReadyWait::reason(Reason::Unavailable);
    };
    let poll = match state.blockers.ready(name) {
        ReadyObservation::Observed(poll) => poll,
        ReadyObservation::Unavailable => return ReadyWait::reason(Reason::Unavailable),
        ReadyObservation::Stale => return ReadyWait::reason(Reason::Stale),
    };
    let remaining = poll
        .expires
        .saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero()
        || poll.board_revision != board_revision
        || poll.control_revision != control_revision
        || control_revision != state.control.revision()
        || poll.config != served.config_snapshot()
    {
        return ReadyWait::reason(Reason::Stale);
    }
    let (reason, candidate) = match poll.candidate {
        Some(card) => {
            let Some(identity) = poll.config.identities.get(&served.name) else {
                return ReadyWait::reason(Reason::Stale);
            };
            match state.control.slots().slot_available_for(
                &served.name,
                name,
                card,
                identity.sessions,
            ) {
                // Mutant (`mutant_expand_wait_hides_later_claimable`): report only the earlier
                // dependency wait even after the later candidate has a slot available.
                Some(true)
                    if !poll.dependencies.is_empty()
                        && bosun_mutant::mutant!("mutant_expand_wait_hides_later_claimable") =>
                {
                    (Reason::Dependencies, None)
                }
                Some(true) => (Reason::NextTick, Some(card)),
                Some(false) => (Reason::Slot, Some(card)),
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
        valid_for_ms: u64::try_from(remaining.as_millis()).ok(),
    }
}
