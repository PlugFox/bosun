//! The bounded web projection of `reflect.get`; the local API also ranks tool command heads.

use std::collections::BTreeMap;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{DeliveryBucket, DeliverySample, ReflectDelivery, ReflectGroup, method};
use bosun_store::CompletionSample;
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
    let reader = served.store.reader();
    let completion_samples = reader
        .completion_samples(p.from_ms, p.to_ms, completion_repo)
        .await
        .map_err(api::failed)?;
    let scope = bosun_heat::Scope {
        from_ms: p.from_ms,
        to_ms: p.to_ms,
        repo: repo_key,
    };
    let card_costs = bosun_heat::card_costs(reader, scope, bosun_queue::lint::acceptance_size)
        .await
        .map_err(api::failed)?;
    let costs = card_costs
        .iter()
        .map(|sample| {
            (
                (sample.item.as_str(), sample.completed_ms),
                sample.eqv_per_acceptance_item,
            )
        })
        .collect();
    let repositories: Vec<_> = snapshot.list.iter().map(|(name, _)| name).collect();
    let groups: Vec<_> = report.groups.iter().map(project_group).collect();
    Ok(json!({
        "identity": report.identity,
        "from_ms": report.from_ms,
        "to_ms": report.to_ms,
        "repo": report.repo,
        "repositories": repositories,
        "groups": groups,
        "delivery": delivery(&completion_samples, &costs),
        "delivery_buckets": bounded.then(|| delivery_buckets(&completion_samples, &costs, p.from_ms, p.to_ms)),
    }))
}

fn delivery_buckets(
    mut rows: &[CompletionSample],
    costs: &BTreeMap<(&str, i64), u64>,
    from_ms: i64,
    to_ms: i64,
) -> Vec<DeliveryBucket> {
    api::chart_bins(from_ms, to_ms)
        .into_iter()
        .map(|bin| {
            let end = rows.partition_point(|row| row.completed_ms < bin.end);
            let (completions, rest) = rows.split_at(end);
            rows = rest;
            DeliveryBucket {
                from_ms: bin.start,
                to_ms: bin.end,
                delivery: delivery(completions, costs),
            }
        })
        .collect()
}

fn delivery(rows: &[CompletionSample], costs: &BTreeMap<(&str, i64), u64>) -> ReflectDelivery {
    ReflectDelivery {
        completed: rows.len(),
        retried: rows.iter().filter(|row| row.attempts > 1).count(),
        queue_ms: median_sample(rows, |row| row.queue_ms),
        agent_ms: median_sample(rows, |row| row.agent_ms),
        checks_ms: median_sample(rows, |row| row.checks_ms),
        tokens: median_sample(rows, |row| row.tokens),
        eqv_per_acceptance_item: median(
            rows.iter()
                .filter_map(|row| costs.get(&(row.item.as_str(), row.completed_ms)).copied())
                .collect(),
        ),
    }
}

fn median_sample(
    rows: &[CompletionSample],
    pick: impl Fn(&CompletionSample) -> Option<i64>,
) -> DeliverySample {
    let values = rows
        .iter()
        .filter_map(|row| {
            // Mutant (`mutant_run_charts_missing_as_zero`): an unrecorded phase is measured as zero.
            let value = pick(row);
            if bosun_mutant::mutant!("mutant_run_charts_missing_as_zero") {
                Some(value.unwrap_or(0))
            } else {
                value
            }
        })
        .filter_map(|value| u64::try_from(value).ok())
        .collect();
    median(values)
}

fn median(mut values: Vec<u64>) -> DeliverySample {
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

#[cfg(test)]
mod tests {
    use super::*;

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
