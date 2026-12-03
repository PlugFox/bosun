//! First-verdict outcomes and the bills of verified deliveries.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use bosun_api::{
    DeliveryCost, DeliveryProfile, DeliverySample, FirstVerdicts, ReflectDelivery,
    ReflectDeliveryGroup, RepoRef,
};
use bosun_store::{CompletionSample, DeliveryRows, Reader, RunProfile};

use crate::Scope;
use crate::card_cost::{
    SessionUsage, acceptance_cost, attributable, bill, usage_by_session, whole_eqv,
};

#[derive(Debug)]
struct Completion {
    row: CompletionSample,
    profile: DeliveryProfile,
    eqv: Option<u64>,
    acceptance_eqv: Option<u64>,
}

#[derive(Debug)]
struct Verdict {
    repo: String,
    ended_ms: i64,
    profile: DeliveryProfile,
    passed: bool,
}

/// The independently dated delivery cohorts of one identity's report.
#[derive(Debug)]
pub struct Delivery {
    completions: Vec<Completion>,
    verdicts: Vec<Verdict>,
}

/// Read the report's delivery cohorts from the identity's store.
///
/// # Errors
///
/// A database error, or a stored value that does not read back.
pub async fn read_delivery(
    reader: &Reader,
    scope: Scope<'_>,
    acceptance_size: impl Fn(&str) -> usize,
) -> Result<Delivery, bosun_store::Error> {
    let rows = reader
        .delivery_rows(scope.from_ms, scope.to_ms, scope.repo)
        .await?;
    Ok(Delivery::from_rows(rows, acceptance_size))
}

impl Delivery {
    fn from_rows(rows: DeliveryRows, acceptance_size: impl Fn(&str) -> usize) -> Self {
        let usage = usage_by_session(&rows.usage);
        let mut by_item: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for run in rows.runs.iter().filter(|run| attributable(run)) {
            by_item.entry(run.item.as_str()).or_default().push(run);
        }
        let completions = rows
            .completions
            .into_iter()
            .map(|row| {
                let runs = by_item
                    .get(row.item.as_str())
                    .map_or(&[][..], Vec::as_slice);
                let profiles: BTreeSet<_> = runs
                    .iter()
                    .map(|run| {
                        profile(
                            Some(&run.provider),
                            Some(&run.session),
                            &run.profile,
                            row.completed_ms,
                            &usage,
                        )
                    })
                    .collect();
                let profile = if profiles.len() > 1 {
                    DeliveryProfile::Mixed
                } else {
                    profiles
                        .into_iter()
                        .next()
                        .unwrap_or_else(unavailable_profile)
                };
                let measured = bill(runs, &rows.table, &usage);
                Completion {
                    row,
                    profile,
                    eqv: measured.map(|(_, cost)| whole_eqv(cost, &rows.table, 1)),
                    acceptance_eqv: measured.and_then(|(accepted, cost)| {
                        acceptance_cost(accepted, cost, &rows.table, &acceptance_size)
                    }),
                }
            })
            .collect();
        let mut verdicts: Vec<_> = rows
            .verdicts
            .chunk_by(|a, b| a.item == b.item)
            .map(|verdicts| {
                // Mutant (`mutant_run_delivery_ignores_first_failed_verdict`): prefer a later pass
                // to the card's first completed verdict.
                let row =
                    if bosun_mutant::mutant!("mutant_run_delivery_ignores_first_failed_verdict") {
                        verdicts
                            .iter()
                            .find(|row| row.passed)
                            .unwrap_or(&verdicts[0])
                    } else {
                        &verdicts[0]
                    };
                Verdict {
                    repo: row.repo.clone(),
                    ended_ms: row.ended_ms,
                    profile: profile(
                        row.provider.as_deref(),
                        row.session.as_deref(),
                        &row.profile,
                        row.started_ms,
                        &usage,
                    ),
                    passed: row.passed,
                }
            })
            .collect();
        verdicts.sort_unstable_by_key(|row| row.ended_ms);
        Self {
            completions,
            verdicts,
        }
    }

    /// Summarize outcomes by verdict end and completions by verified Done within this interval.
    #[must_use]
    pub fn summary(&self, range: Range<i64>) -> ReflectDelivery {
        let completions = in_range(&self.completions, &range, |row| row.row.completed_ms);
        let verdicts = in_range(&self.verdicts, &range, |row| row.ended_ms);
        ReflectDelivery {
            completed: completions.len(),
            retried: completions
                .iter()
                .filter(|row| row.row.attempts > 1)
                .count(),
            queue_ms: phase(completions, |row| row.queue_ms),
            agent_ms: phase(completions, |row| row.agent_ms),
            checks_ms: phase(completions, |row| row.checks_ms),
            tokens: phase(completions, |row| row.tokens),
            first_verdicts: FirstVerdicts {
                total: verdicts.len(),
                passed: verdicts.iter().filter(|row| row.passed).count(),
            },
            eqv_per_completed_card: cost(completions.iter().filter_map(|row| row.eqv).collect()),
            eqv_per_acceptance_item: median(
                completions
                    .iter()
                    .filter_map(|row| row.acceptance_eqv)
                    .collect(),
            ),
        }
    }

    /// Summarize the full range by repository and recorded execution profile.
    pub fn groups(&self, repo_ref: impl Fn(&str) -> RepoRef) -> Vec<ReflectDeliveryGroup> {
        #[derive(Default)]
        struct Group {
            verdicts: FirstVerdicts,
            completed: usize,
            costs: Vec<u64>,
        }
        let mut groups: BTreeMap<_, Group> = BTreeMap::new();
        for row in &self.verdicts {
            let group = groups.entry((row.repo.as_str(), &row.profile)).or_default();
            group.verdicts.total += 1;
            group.verdicts.passed += usize::from(row.passed);
        }
        for row in &self.completions {
            let group = groups
                .entry((row.row.repo.as_str(), &row.profile))
                .or_default();
            group.completed += 1;
            group.costs.extend(row.eqv);
        }
        groups
            .into_iter()
            .map(|((repo, profile), group)| ReflectDeliveryGroup {
                repo: repo_ref(repo),
                profile: profile.clone(),
                first_verdicts: group.verdicts,
                completed: group.completed,
                eqv_per_completed_card: cost(group.costs),
            })
            .collect()
    }
}

fn unavailable_profile() -> DeliveryProfile {
    DeliveryProfile::Run {
        provider: None,
        model: None,
        effort: None,
        preset: None,
    }
}

fn profile(
    provider: Option<&str>,
    session: Option<&str>,
    recorded: &RunProfile,
    cutoff: i64,
    usage: &SessionUsage<'_>,
) -> DeliveryProfile {
    let Some(provider) = provider else {
        return unavailable_profile();
    };
    let contract: serde_json::Value = recorded
        .contract_json
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let setting = |key: &str| contract[key].as_str().map(str::to_owned);
    let model = setting("session_model")
        .or_else(|| setting("model"))
        .or_else(|| {
            let messages = usage.get(&(provider, session?))?;
            let observed = |end| {
                messages
                    .iter()
                    .rev()
                    .find(|row| row.agent.is_none() && row.ts_ms <= end)
            };
            observed(recorded.run_ended_ms.unwrap_or(cutoff).min(cutoff))
                .or_else(|| observed(cutoff))
                .map(|row| row.model.clone())
        });
    let selected = || recorded.preset.clone().or_else(|| setting("preset"));
    // Mutant (`mutant_run_delivery_groups_by_requested_preset`): assign a fallback run to
    // the originally requested preset.
    let preset = if bosun_mutant::mutant!("mutant_run_delivery_groups_by_requested_preset") {
        setting("preset_first").or_else(selected)
    } else {
        selected()
    };
    DeliveryProfile::Run {
        provider: Some(provider.to_owned()),
        model,
        effort: recorded
            .effort
            .clone()
            .or_else(|| setting("session_effort")),
        preset,
    }
}

fn in_range<'a, T>(rows: &'a [T], range: &Range<i64>, time: impl Fn(&T) -> i64) -> &'a [T] {
    let start = rows.partition_point(|row| time(row) < range.start);
    let rows = &rows[start..];
    &rows[..rows.partition_point(|row| time(row) < range.end)]
}

fn phase(rows: &[Completion], pick: impl Fn(&CompletionSample) -> Option<i64>) -> DeliverySample {
    median(
        rows.iter()
            .filter_map(|row| {
                let value = pick(&row.row);
                // Mutant (`mutant_run_charts_missing_as_zero`): treat an unrecorded phase as measured zero.
                if bosun_mutant::mutant!("mutant_run_charts_missing_as_zero") {
                    Some(value.unwrap_or(0))
                } else {
                    value
                }
            })
            .filter_map(|value| u64::try_from(value).ok())
            .collect(),
    )
}

fn cost(values: Vec<u64>) -> DeliveryCost {
    let total = (!values.is_empty()).then(|| values.iter().copied().fold(0, u64::saturating_add));
    let DeliverySample { median, samples } = median(values);
    DeliveryCost {
        median,
        total,
        samples,
    }
}

fn median(mut values: Vec<u64>) -> DeliverySample {
    values.sort_unstable();
    let samples = values.len();
    DeliverySample {
        median: (samples > 0).then(|| values[(samples - 1) / 2].midpoint(values[samples / 2])),
        samples,
    }
}

#[cfg(test)]
mod tests;
