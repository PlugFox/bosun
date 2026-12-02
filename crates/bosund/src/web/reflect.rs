//! The bounded web projection of `reflect.get`; the local API also ranks tool command heads.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{ReflectGroup, method};
use serde_json::{Value, json};

use crate::{api, delivery, state::State};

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
    let report = api::reflect(served, &snapshot, &p).await?;
    let repo_key = p.repo.as_ref().and_then(|wanted| {
        snapshot
            .list
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, repo)| repo.key.as_str())
    });
    // Mutant (`mutant_run_charts_mixes_repos`): chart completions include all repositories.
    let completion_repo = if bosun_mutant::mutant!("mutant_run_charts_mixes_repos") {
        None
    } else {
        repo_key
    };
    let scope = bosun_heat::Scope {
        from_ms: p.from_ms,
        to_ms: p.to_ms,
        repo: repo_key,
    };
    let (delivery, delivery_buckets) =
        delivery::read(served.store.reader(), scope, completion_repo, bounded)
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
        "delivery": delivery,
        "delivery_buckets": delivery_buckets,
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use bosun_api::DeliverySample;
    use bosun_store::CompletionSample;

    use crate::delivery::{delivery, delivery_buckets};

    #[test]
    fn delivery_bins_keep_missing_phase_samples_out_of_the_median() {
        const DAY: i64 = 86_400_000;
        let before = CompletionSample {
            item: "first".to_owned(),
            completed_ms: DAY - 1,
            attempts: 2,
            queue_ms: Some(0),
            agent_ms: None,
            checks_ms: Some(30),
            tokens: None,
        };
        let after = CompletionSample {
            item: "second".to_owned(),
            completed_ms: DAY,
            attempts: 1,
            queue_ms: None,
            agent_ms: Some(20),
            checks_ms: None,
            tokens: None,
        };
        let rows = [before, after];
        let costs = BTreeMap::from([(("first", DAY - 1), 800), (("second", DAY + 1), 200)]);
        let bins = delivery_buckets(&rows, &costs, DAY - 1, 2 * DAY + 1);
        assert_eq!(bins.len(), 3);
        assert_eq!((bins[0].from_ms, bins[0].to_ms), (DAY - 1, DAY));
        assert_eq!((bins[1].from_ms, bins[1].to_ms), (DAY, 2 * DAY));
        assert_eq!(bins[2].delivery.completed, 0);
        assert_eq!(bins[0].delivery.retried, 1);
        assert_eq!(bins[1].delivery.retried, 0);
        assert_eq!(
            bins[0].delivery.queue_ms,
            DeliverySample {
                median: Some(0),
                samples: 1
            }
        );
        assert_eq!(
            bins[0].delivery.agent_ms,
            DeliverySample {
                median: None,
                samples: 0
            }
        );
        assert_eq!(
            bins[1].delivery.agent_ms,
            DeliverySample {
                median: Some(20),
                samples: 1
            }
        );
        let totals = delivery(&rows, &costs);
        assert_eq!(
            totals.completed,
            bins.iter().map(|bin| bin.delivery.completed).sum::<usize>()
        );
        assert_eq!(
            totals.checks_ms,
            DeliverySample {
                median: Some(30),
                samples: 1
            }
        );
        assert_eq!(totals.queue_ms, bins[0].delivery.queue_ms);
        assert_eq!(
            totals.eqv_per_acceptance_item,
            DeliverySample {
                median: Some(800),
                samples: 1
            }
        );
        assert_eq!(
            bins[0].delivery.eqv_per_acceptance_item,
            totals.eqv_per_acceptance_item
        );
        assert_eq!(
            bins[1].delivery.eqv_per_acceptance_item,
            DeliverySample::default()
        );
    }
}
