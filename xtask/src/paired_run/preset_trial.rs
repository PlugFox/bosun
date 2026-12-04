//! Matched preset trials with two repeat baselines and all-attempt cost accounting.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Arm, Card, with_data_origin};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TaskClass {
    Routine,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FirstVerdict {
    Pass,
    Fail,
    NotRun,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Study {
    pub(super) minimum_pairs: usize,
    pub(super) baselines: [Arm; 2],
    pub(super) candidate: Arm,
}

const PINNED_CONTROLS: &[&str] = &[
    "cache",
    "fallback",
    "permissions",
    "prices",
    "prompt",
    "runner",
    "speed",
    "tool_output",
    "verdict",
];

fn validate_arm(arm: &mut Arm) -> Result<TaskClass, String> {
    arm.prepare()?;
    let fixed = &arm.fixed;
    let setting = match arm.variable.as_str() {
        "model" => &fixed.model,
        "effort" => &fixed.effort,
        _ => return Err("preset trial variable must be model or effort".into()),
    };
    if &arm.setting != setting {
        return Err("preset trial setting must match the resolved model or effort".into());
    }
    if !matches!(fixed.provider.as_str(), "claude" | "codex") {
        return Err("preset trial provider must be claude or codex".into());
    }
    if arm
        .preset
        .as_ref()
        .is_none_or(|label| label.trim().is_empty())
    {
        return Err("preset trial captures need a preset label".into());
    }
    for key in PINNED_CONTROLS {
        if !fixed.controls.contains_key(*key) {
            return Err(format!("preset trial captures need a pinned {key} control"));
        }
    }
    let class = arm.cards[0]
        .task_class
        .filter(|&class| arm.cards.iter().all(|card| card.task_class == Some(class)))
        .ok_or("each preset trial arm needs cards of one declared task class")?;
    Ok(class)
}

fn validate_pair(baseline: &Arm, other: &Arm, trial: bool) -> Result<(), String> {
    let a = &baseline.fixed;
    let b = &other.fixed;
    if baseline.data_origin != other.data_origin {
        return Err("arms differ in data origin".into());
    }
    if a.provider != b.provider || baseline.cards[0].task_class != other.cards[0].task_class {
        return Err("preset trial arms must share a provider and task class".into());
    }
    if a.base != b.base || a.reference_model != b.reference_model || a.controls != b.controls {
        return Err("preset trial arms differ in fixed covariates".into());
    }
    if baseline
        .cards
        .iter()
        .map(|c| (&c.id, &c.shape))
        .ne(other.cards.iter().map(|c| (&c.id, &c.shape)))
    {
        return Err("preset trial arms differ in card IDs or shapes".into());
    }
    if baseline.variable != other.variable || (baseline.preset != other.preset) != trial {
        return Err("preset trial needs the same variable, a repeated preset and a distinct candidate preset".into());
    }
    let model_changed = a.model != b.model;
    let effort_changed = a.effort != b.effort;
    let (declared_changed, other_changed) = if baseline.variable == "model" {
        (model_changed, effort_changed)
    } else {
        (effort_changed, model_changed)
    };
    // Mutant (`mutant_run_preset_trial_compares_two_changes`): allow both model and effort to change.
    let allow_two_changes =
        trial && bosun_mutant::mutant!("mutant_run_preset_trial_compares_two_changes");
    if declared_changed != trial || (other_changed && !allow_two_changes) {
        return Err(
            "preset trial must change exactly the declared factor and repeat must change neither"
                .into(),
        );
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Outcomes {
    first_verdicts: usize,
    first_verdict_passes: usize,
    verified_completions: usize,
}

impl Outcomes {
    fn at_least(&self, baseline: &Self) -> bool {
        self.first_verdicts >= baseline.first_verdicts
            && self.first_verdict_passes >= baseline.first_verdict_passes
            && self.verified_completions >= baseline.verified_completions
    }
}

#[derive(Debug, Default, Serialize)]
struct Missing<'a> {
    first_verdict: Vec<&'a str>,
    completion: Vec<&'a str>,
    eqv: Vec<&'a str>,
}

#[derive(Debug, Serialize)]
struct Summary<'a> {
    run: &'a str,
    preset: Option<&'a str>,
    model: &'a str,
    effort: &'a str,
    cards: usize,
    attempts: usize,
    #[serde(flatten)]
    outcomes: Outcomes,
    priced_eqv: f64,
    total_eqv: Option<f64>,
    eqv_per_verified_completion: Option<f64>,
    missing: Missing<'a>,
}

fn complete_usage(card: &Card) -> bool {
    card.usage_complete == Some(true)
        && card.has_complete_history()
        && card
            .reflect
            .as_ref()
            .is_none_or(|r| r.attempts as usize <= card.attempts.len())
        && card.attempts.iter().all(|attempt| {
            attempt
                .sums
                .as_ref()
                .is_some_and(|sums| sums.unpriced_messages == 0)
        })
}

#[allow(
    clippy::cast_precision_loss,
    reason = "display a ratio in approximate API eqv units"
)]
fn summarize(arm: &Arm) -> Summary<'_> {
    let mut outcomes = Outcomes::default();
    let mut missing = Missing::default();
    let mut attempts = 0;
    let mut priced_eqv = 0.0;
    for card in &arm.cards {
        match card.first_verdict {
            Some(FirstVerdict::Pass) => {
                outcomes.first_verdicts += 1;
                outcomes.first_verdict_passes += 1;
            }
            Some(FirstVerdict::Fail) => outcomes.first_verdicts += 1,
            Some(FirstVerdict::NotRun) => (),
            None => missing.first_verdict.push(&card.id),
        }
        match card.verified {
            Some(true) => outcomes.verified_completions += 1,
            Some(false) => (),
            None => missing.completion.push(&card.id),
        }
        if !complete_usage(card) {
            missing.eqv.push(&card.id);
        }
        attempts += card.attempts.len();
        priced_eqv += card
            .attempts
            .iter()
            .filter_map(|a| a.sums.as_ref())
            .map(|s| s.eqv)
            .sum::<f64>();
    }
    let total_eqv = missing.eqv.is_empty().then_some(priced_eqv);
    let eqv_per_verified_completion = total_eqv
        .filter(|_| missing.completion.is_empty() && outcomes.verified_completions > 0)
        .map(|eqv| eqv / outcomes.verified_completions as f64);
    Summary {
        run: &arm.run,
        preset: arm.preset.as_deref(),
        model: &arm.fixed.model,
        effort: &arm.fixed.effort,
        cards: arm.cards.len(),
        attempts,
        outcomes,
        priced_eqv,
        total_eqv,
        eqv_per_verified_completion,
        missing,
    }
}

pub(super) fn compare(mut study: Study) -> Result<Value, String> {
    if study.minimum_pairs == 0 {
        return Err("preset trial minimum_pairs must be positive".into());
    }
    let [baseline, repeat] = &mut study.baselines;
    let candidate = &mut study.candidate;
    let task_class = validate_arm(baseline)?;
    validate_arm(repeat)?;
    validate_arm(candidate)?;
    if baseline.run == repeat.run || baseline.run == candidate.run || repeat.run == candidate.run {
        return Err("preset trial captures must have distinct run labels".into());
    }
    validate_pair(baseline, repeat, false)?;
    validate_pair(baseline, candidate, true)?;

    let first = summarize(baseline);
    let second = summarize(repeat);
    let trial = summarize(candidate);
    let summaries = [&first, &second, &trial];
    let priced_eqv_all_arms: f64 = summaries.iter().map(|arm| arm.priced_eqv).sum();
    let total_eqv_all_arms: Option<f64> = summaries.iter().map(|arm| arm.total_eqv).sum();
    let missing_pairs: BTreeSet<_> = summaries
        .into_iter()
        .flat_map(|arm| {
            [
                &arm.missing.first_verdict,
                &arm.missing.completion,
                &arm.missing.eqv,
            ]
        })
        .flatten()
        .collect();
    let pairs = baseline.cards.len();
    let complete_pairs = pairs - missing_pairs.len();
    let minimum_met = complete_pairs >= study.minimum_pairs;
    let full_coverage = missing_pairs.is_empty();
    let stable_baseline = first.outcomes == second.outcomes;
    let no_regression =
        trial.outcomes.at_least(&first.outcomes) && trial.outcomes.at_least(&second.outcomes);

    let base_costs = first
        .eqv_per_verified_completion
        .zip(second.eqv_per_verified_completion);
    let noise = base_costs.map(|(a, b)| (a - b).abs());
    let savings = base_costs
        .zip(trial.eqv_per_verified_completion)
        .map(|((a, b), c)| [a - c, b - c]);
    let above_noise = savings
        .zip(noise)
        .is_some_and(|(deltas, floor)| deltas.into_iter().all(|delta| delta > floor));
    // Mutant (`mutant_run_preset_trial_recommends_on_raw_cost`): choose the cheapest raw spend without the decision gates.
    let recommend = if bosun_mutant::mutant!("mutant_run_preset_trial_recommends_on_raw_cost") {
        trial.priced_eqv < first.priced_eqv.min(second.priced_eqv)
    } else {
        minimum_met && full_coverage && stable_baseline && no_regression && above_noise
    };
    let recommendation = recommend.then(|| {
        json!({
            "provider": candidate.fixed.provider,
            "task_class": task_class,
            "preset": candidate.preset,
            "model": candidate.fixed.model,
            "effort": candidate.fixed.effort,
        })
    });
    let result = json!({
        "provider": baseline.fixed.provider,
        "task_class": task_class,
        "variable": baseline.variable,
        "reference_model": baseline.fixed.reference_model,
        "baselines": [first, second],
        "candidate": trial,
        "pairs": pairs,
        "complete_pairs": complete_pairs,
        "missing_pairs": missing_pairs,
        "minimum_pairs": study.minimum_pairs,
        "priced_eqv_all_arms": priced_eqv_all_arms,
        "total_eqv_all_arms": total_eqv_all_arms,
        "repeat_noise_floor_eqv_per_verified_completion": noise,
        "savings_eqv_per_verified_completion_against_baselines": savings,
        "decision": { "minimum_met": minimum_met, "full_coverage": full_coverage,
            "stable_baseline": stable_baseline, "no_regression": no_regression, "above_noise": above_noise },
        "recommendation": recommendation,
    });
    Ok(with_data_origin(result, baseline.data_origin))
}

#[cfg(test)]
mod tests;
