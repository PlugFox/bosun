//! Successful completion metrics shared by the dashboard and Telegram.

use std::collections::BTreeMap;

use bosun_api::{DeliveryBucket, DeliverySample, ReflectDelivery};
use bosun_heat::Scope;
use bosun_store::{CompletionSample, Error, Reader};

pub(crate) async fn read(
    reader: &Reader,
    scope: Scope<'_>,
    completion_repo: Option<&str>,
    bounded: bool,
) -> Result<(ReflectDelivery, Option<Vec<DeliveryBucket>>), Error> {
    let rows = reader
        .completion_samples(scope.from_ms, scope.to_ms, completion_repo)
        .await?;
    let card_costs =
        bosun_heat::card_costs(reader, scope, bosun_queue::lint::acceptance_size).await?;
    let costs = card_costs
        .iter()
        .map(|sample| {
            (
                (sample.item.as_str(), sample.completed_ms),
                sample.eqv_per_acceptance_item,
            )
        })
        .collect();
    Ok((
        delivery(&rows, &costs),
        bounded.then(|| delivery_buckets(&rows, &costs, scope.from_ms, scope.to_ms)),
    ))
}

pub(crate) fn delivery_buckets(
    mut rows: &[CompletionSample],
    costs: &BTreeMap<(&str, i64), u64>,
    from_ms: i64,
    to_ms: i64,
) -> Vec<DeliveryBucket> {
    crate::api::chart_bins(from_ms, to_ms)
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

pub(crate) fn delivery(
    rows: &[CompletionSample],
    costs: &BTreeMap<(&str, i64), u64>,
) -> ReflectDelivery {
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
