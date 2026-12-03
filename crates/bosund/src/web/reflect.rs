//! The bounded web projection of `reflect.get`; the local API also ranks tool command heads.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{ReflectGroup, method};
use serde_json::{Value, json};

use crate::{api, state::State};

pub(super) async fn get(state: &State, params: Value) -> Result<Value, ErrorObject> {
    let p = api::params::<method::ReflectGet>(params)?;
    // Mutant (`mutant_night_web_reflect_unbounded`): skip the dashboard's range cap.
    let bounded = api::valid_chart_range(p.from_ms, p.to_ms);
    if !bosun_mutant::mutant!("mutant_night_web_reflect_unbounded") && !bounded {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            "Invalid reflection range",
        ));
    }

    let served = state.identity(&p.identity)?;
    let snapshot = served.repos.snapshot();
    let report = api::reflect(served, &snapshot, &p, true).await?;
    let repositories: Vec<_> = snapshot.list.iter().map(|(name, _)| name).collect();
    let groups: Vec<_> = report.groups.iter().map(project_group).collect();
    Ok(json!({
        "identity": report.identity,
        "from_ms": report.from_ms,
        "to_ms": report.to_ms,
        "repo": report.repo,
        "repositories": repositories,
        "groups": groups,
        "delivery": report.delivery,
        "delivery_buckets": report.delivery_buckets,
        "delivery_groups": report.delivery_groups,
    }))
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
