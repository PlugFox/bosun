//! The bounded web projection of `reflect.get`; the local API also ranks tool command heads.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{DeliverySample, ReflectDelivery, ReflectGroup, method};
use bosun_store::CompletionSample;
use serde_json::{Value, json};

use crate::{api, state::State};

const MAX_RANGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(super) async fn get(state: &State, params: Value) -> Result<Value, ErrorObject> {
    let p = api::params::<method::ReflectGet>(params)?;
    // Mutant (`mutant_night_web_reflect_unbounded`): skip the dashboard's range cap.
    if !bosun_mutant::mutant!("mutant_night_web_reflect_unbounded")
        && !p
            .to_ms
            .checked_sub(p.from_ms)
            .is_some_and(|ms| (1..=MAX_RANGE_MS).contains(&ms))
    {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            "Invalid reflection range",
        ));
    }

    let served = state.identity(&p.identity)?;
    let snapshot = served.repos.snapshot();
    let report = api::reflect(served, &snapshot, &p).await?;
    let repo_key = p.repo.as_ref().and_then(|wanted| {
        snapshot
            .list
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, repo)| repo.key.as_str())
    });
    let completion_samples = served
        .store
        .reader()
        .completion_samples(p.from_ms, p.to_ms, repo_key)
        .await
        .map_err(api::failed)?;
    let repositories: Vec<_> = snapshot.list.iter().map(|(name, _)| name).collect();
    let groups: Vec<_> = report.groups.iter().map(project_group).collect();
    Ok(json!({
        "identity": report.identity,
        "from_ms": report.from_ms,
        "to_ms": report.to_ms,
        "repo": report.repo,
        "repositories": repositories,
        "groups": groups,
        "delivery": delivery(&completion_samples),
    }))
}

fn delivery(rows: &[CompletionSample]) -> ReflectDelivery {
    ReflectDelivery {
        completed: rows.len(),
        retried: rows.iter().filter(|row| row.attempts > 1).count(),
        queue_ms: median_sample(rows, |row| row.queue_ms),
        agent_ms: median_sample(rows, |row| row.agent_ms),
        checks_ms: median_sample(rows, |row| row.checks_ms),
        tokens: median_sample(rows, |row| row.tokens),
    }
}

fn median_sample(
    rows: &[CompletionSample],
    pick: impl Fn(&CompletionSample) -> Option<i64>,
) -> DeliverySample {
    let mut values: Vec<u64> = rows
        .iter()
        .filter_map(pick)
        .filter_map(|value| u64::try_from(value).ok())
        .collect();
    values.sort_unstable();
    let samples = values.len();
    DeliverySample {
        median: (samples > 0).then(|| values[(samples - 1) / 2].midpoint(values[samples / 2])),
        samples,
    }
}

fn project_group(group: &ReflectGroup) -> Value {
    let steps: Vec<_> = group
        .steps
        .iter()
        .filter(|step| !step.nested)
        .map(|step| {
            // Mutant (`mutant_night_web_reflect_nested_time`): add nested spans to their outer step.
            let total_ms = if bosun_mutant::mutant!("mutant_night_web_reflect_nested_time") {
                step.total_ms
                    + group
                        .steps
                        .iter()
                        .filter(|nested| nested.nested && nested.step == step.step)
                        .map(|nested| nested.total_ms)
                        .sum::<u64>()
            } else {
                step.total_ms
            };
            json!({
                "step": step.step,
                "attempts": step.attempts,
                "total_ms": total_ms,
                "median_ms": step.median_ms,
                "p90_ms": step.p90_ms,
            })
        })
        .collect();
    let session = group.session.as_ref().map(|session| {
        json!({
            "tools_ms": session.tools_ms,
            "model_ms": session.model_ms,
            "subagent_ms": session.subagent_ms,
            "untimed_calls": session.untimed_calls,
        })
    });
    let tokens = group.tokens.as_ref().map(|tokens| {
        json!({
            "eqv_per_attempt_median": tokens.eqv_per_attempt_median,
        })
    });
    let slowest: Vec<_> = group
        .slowest
        .iter()
        .map(|attempt| {
            json!({
                "item": attempt.item,
                "attempt": attempt.attempt,
                "wall_ms": attempt.wall_ms,
                "session_ms": attempt.session_ms,
                "verdict_ms": attempt.verdict_ms,
                "eqv": attempt.eqv,
            })
        })
        .collect();
    json!({
        "repo": group.repo,
        "provider": group.provider,
        "items": group.items,
        "attempts": group.attempts,
        "timed_attempts": group.timed_attempts,
        "wall_ms": group.wall_ms,
        "parked_ms": group.parked_ms,
        "other_ms": group.other_ms,
        "steps": steps,
        "session": session,
        "session_reason": group.session_reason,
        "tokens": tokens,
        "slowest": slowest,
    })
}
