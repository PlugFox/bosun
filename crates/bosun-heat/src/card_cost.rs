//! One input-equivalent cost sample per successful delivery with a measurable contract and bill.

use std::collections::{BTreeMap, BTreeSet};

use bosun_core::{Cost, PriceTable};
use bosun_store::{CompletionRun, Reader, UsageRow};

use crate::exact::{Scope, rates};

/// The delivery's cost in whole input-equivalent tokens per accepted checklist item.
#[derive(Debug)]
pub struct CardCost {
    pub item: String,
    pub repo: String,
    pub completed_ms: i64,
    /// The provider of the accepted attempt's last spawn.
    pub provider: String,
    pub eqv_per_acceptance_item: u64,
}

pub(crate) fn attributable(run: &CompletionRun) -> bool {
    // Mutant (`mutant_run_cost_counts_pending_attempt`): charge sessions of attempts
    // that had not ended at delivery.
    bosun_mutant::mutant!("mutant_run_cost_counts_pending_attempt")
        || run
            .attempt_ended_ms
            .is_some_and(|end| end <= run.completed_ms)
}

/// Read the measured costs in the delivery cohort. Missing bills and denominators have no sample.
///
/// `acceptance_size` is the queue's count of top-level list items in the snapshot body.
///
/// # Errors
///
/// A database error, or a stored value that does not read back.
pub async fn card_costs(
    reader: &Reader,
    scope: Scope<'_>,
    acceptance_size: impl Fn(&str) -> usize,
) -> Result<Vec<CardCost>, bosun_store::Error> {
    let Some((runs, table, usage)) = reader
        .completion_usage(scope.from_ms, scope.to_ms, scope.repo)
        .await?
    else {
        return Ok(Vec::new());
    };
    Ok(samples(&runs, &table, &usage, acceptance_size))
}

fn samples(
    runs: &[CompletionRun],
    table: &PriceTable,
    usage: &[UsageRow],
    acceptance_size: impl Fn(&str) -> usize,
) -> Vec<CardCost> {
    let usage = usage_by_session(usage);
    runs.chunk_by(|a, b| a.item == b.item)
        .filter_map(|runs| {
            let runs: Vec<_> = runs.iter().filter(|run| attributable(run)).collect();
            let (accepted, cost) = bill(&runs, table, &usage)?;
            Some(CardCost {
                item: accepted.item.clone(),
                repo: accepted.repo.clone(),
                completed_ms: accepted.completed_ms,
                provider: accepted.provider.clone(),
                eqv_per_acceptance_item: acceptance_cost(accepted, cost, table, &acceptance_size)?,
            })
        })
        .collect()
}

pub(crate) type SessionUsage<'a> = BTreeMap<(&'a str, &'a str), Vec<&'a UsageRow>>;

pub(crate) fn usage_by_session(usage: &[UsageRow]) -> SessionUsage<'_> {
    let mut sessions: SessionUsage<'_> = BTreeMap::new();
    for row in usage {
        sessions
            .entry((&row.provider, &row.session))
            .or_default()
            .push(row);
    }
    sessions
}

pub(crate) fn bill<'a>(
    runs: &[&'a CompletionRun],
    table: &PriceTable,
    usage: &SessionUsage<'_>,
) -> Option<(&'a CompletionRun, Cost)> {
    let accepted = runs
        .iter()
        .rfind(|run| run.attempt == run.accepted_attempt)?;
    if runs.iter().any(|run| run.transcript_incomplete) {
        return None;
    }
    let sessions: BTreeSet<_> = runs
        .iter()
        .map(|r| (r.provider.as_str(), r.session.as_str()))
        .collect();
    let mut cost = Cost::ZERO;
    for key in sessions {
        let mut main = false;
        for row in usage
            .get(&key)?
            .iter()
            .take_while(|r| r.ts_ms <= accepted.completed_ms)
        {
            main |= row.agent.is_none();
            cost = cost + rates(table, row)?.cost(&row.tokens);
        }
        if !main {
            return None;
        }
    }
    Some((accepted, cost))
}

pub(crate) fn acceptance_cost(
    accepted: &CompletionRun,
    cost: Cost,
    table: &PriceTable,
    acceptance_size: &impl Fn(&str) -> usize,
) -> Option<u64> {
    let items = acceptance_size(accepted.snapshot_body.as_deref()?);
    (items > 0).then(|| whole_eqv(cost, table, items))
}

pub(crate) fn whole_eqv(cost: Cost, table: &PriceTable, denominator: usize) -> u64 {
    let unit = u128::from(table.eqv(cost).reference_input());
    u64::try_from(cost.picodollars / (unit * denominator as u128)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
