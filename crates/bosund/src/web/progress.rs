//! Extra observations for one repository on the dashboard's `status.overview` read.

use std::time::Duration;

use bosun_api::method;
use bosun_api::rpc::{ErrorObject, code};
use bosun_config::Repo;
use bosun_core::ItemId;
use bosun_git::Git;
use bosun_store::BatchCheckCommit;
use serde_json::{Value, json};

use crate::overview::{batch_check_history, batch_check_view};
use crate::repo_set::Snapshot;
use crate::{
    api,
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
        let active = served.config_snapshot();
        let batch_config = active
            .repos
            .get(name)
            .filter(|active| active.identity == served.name && active.key == config.key)
            .unwrap_or(config);
        result["progress"] = json!({
            "repo": repo.repo, "model": model, "next_ready": next_ready,
            "recent_verifications": recent_verifications,
            "batch_verification": batch_verification(served, &repos, name, batch_config).await?,
        });
    }
    Ok(result)
}

async fn batch_verification(
    served: &Served,
    repos: &Snapshot,
    name: &str,
    repo: &Repo,
) -> Result<Value, ErrorObject> {
    let tip = local_tip(repo).await;
    let history = batch_check_history(served, repos, name, tip.as_ref()).await?;
    Ok(json!({
        "enabled": repo.post_batch.is_some(),
        "current_commit": tip.as_ref().map(BatchCheckCommit::as_str),
        "check": history.check.map(batch_check_view),
        "last_attempt": history.last_attempt.map(batch_check_view),
        "last_successful_commit": history.last_successful_commit,
    }))
}

async fn local_tip(repo: &Repo) -> Option<BatchCheckCommit> {
    let reference = repo.landing.target.as_ref().map_or_else(
        || "HEAD^{commit}".to_owned(),
        |branch| format!("refs/heads/{branch}^{{commit}}"),
    );
    let git = Git::new(&repo.path);
    let mut command = tokio::process::Command::from(git.command_with_args(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &reference,
    ]));
    // A partial checkout must not turn an observation into a fetch or resolve replaced objects.
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(2), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    BatchCheckCommit::parse(std::str::from_utf8(&output.stdout).ok()?.trim())
}
