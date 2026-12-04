//! Extra observations for one repository on the dashboard's `status.overview` read.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CurrentBatchCheckState, method};
use bosun_core::ItemId;
use serde_json::{Value, json};

use crate::{api, overview::current_batch_check, state::State};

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
        let batch = current_batch_check(reader, &served.config_snapshot(), &repos, name).await?;
        result["progress"] = json!({
            "repo": repo.repo, "model": model, "next_ready": next_ready,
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
