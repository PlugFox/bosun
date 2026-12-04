//! Offline comparison of paired cards using sanitized slices of Reflect and exact reports.

use std::collections::BTreeMap;
use std::fs;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod export;
mod preset_trial;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Arm {
    #[serde(skip_serializing_if = "Option::is_none")]
    data_origin: Option<DataOrigin>,
    run: String,
    fixed: Covariates,
    variable: String,
    setting: String,
    preset: Option<String>,
    cards: Vec<Card>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DataOrigin {
    Synthetic,
    Measured,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AttemptHistory {
    Complete,
    Incomplete,
    Unknown,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Covariates {
    base: String,
    provider: String,
    model: String,
    effort: String,
    reference_model: String,
    controls: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Card {
    id: String,
    shape: String,
    reflect: Option<Reflection>,
    attempts: Vec<Attempt>,
    task_class: Option<preset_trial::TaskClass>,
    first_verdict: Option<preset_trial::FirstVerdict>,
    verified: Option<bool>,
    usage_complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt_history: Option<AttemptHistory>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reflection {
    attempts: u32,
    timed_attempts: u32,
    wall_ms: u64,
    session: Option<Session>,
    tokens: Option<ReflectCost>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Session {
    model_ms: u64,
    tools_ms: u64,
    untimed_calls: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReflectCost {
    eqv: u64,
    cache_read_eqv: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    number: u32,
    state: Option<State>,
    sums: Option<Usage>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Spawned,
    Exited,
    Killed,
    Limited,
    VerdictPending,
    VerdictRunning,
    Pass,
    Fail,
    Flaky,
    Timeout,
}

impl State {
    fn first_pass(&self) -> Option<bool> {
        match self {
            Self::Pass => Some(true),
            Self::Fail | Self::Flaky | Self::Timeout => Some(false),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Usage {
    messages: u64,
    input: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
    cache_read: u64,
    eqv: f64,
    unpriced_messages: u64,
}

#[derive(Debug, Clone, Copy)]
enum Comparison {
    Repeat,
    Trial,
}

impl Arm {
    fn prepare(&mut self) -> Result<(), String> {
        let fixed = &self.fixed;
        if [
            &self.run,
            &self.variable,
            &self.setting,
            &fixed.base,
            &fixed.provider,
            &fixed.model,
            &fixed.effort,
            &fixed.reference_model,
        ]
        .into_iter()
        .chain(fixed.controls.iter().flat_map(|(key, value)| [key, value]))
        .any(|label| label.trim().is_empty())
        {
            return Err(
                "run, variable, setting and fixed covariates require nonempty labels".into(),
            );
        }
        self.cards.sort_by(|a, b| a.id.cmp(&b.id));
        if self.cards.is_empty() || self.cards.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err("each arm needs a nonempty card set with unique IDs".into());
        }
        for card in &self.cards {
            card.validate()?;
        }
        Ok(())
    }
}

impl Card {
    fn has_complete_history(&self) -> bool {
        matches!(self.attempt_history, None | Some(AttemptHistory::Complete))
    }

    #[allow(clippy::cast_precision_loss, reason = "bound the approximate API eqv")]
    fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() || self.shape.trim().is_empty() {
            return Err("each card needs a nonempty ID and shape".into());
        }
        if self.has_complete_history()
            && self
                .attempts
                .iter()
                .zip(1..)
                .any(|(row, n)| row.number != n)
        {
            return Err(format!(
                "{}: report attempts must be ordered from 1",
                self.id
            ));
        }
        if !self.has_complete_history()
            && (self.attempts.first().is_some_and(|row| row.number == 0)
                || self
                    .attempts
                    .windows(2)
                    .any(|pair| pair[0].number >= pair[1].number))
        {
            return Err(format!(
                "{}: attempt numbers must be positive and unique",
                self.id
            ));
        }
        if self
            .attempts
            .iter()
            .filter_map(|row| row.sums.as_ref())
            .any(|sums| {
                // Report eqv divides a u128 cost by a positive reference rate.
                !(0.0..=u128::MAX as f64).contains(&sums.eqv)
                    || sums.unpriced_messages > sums.messages
            })
        {
            return Err(format!("{}: invalid report usage", self.id));
        }
        if let Some(reflect) = &self.reflect
            && (reflect.attempts == 0
                || reflect.timed_attempts > reflect.attempts
                || reflect.session.as_ref().is_some_and(|session| {
                    u128::from(session.model_ms) + u128::from(session.tools_ms)
                        > u128::from(reflect.wall_ms)
                })
                || reflect
                    .tokens
                    .as_ref()
                    .is_some_and(|tokens| tokens.cache_read_eqv > tokens.eqv))
        {
            return Err(format!("{}: inconsistent reflect counts", self.id));
        }
        Ok(())
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "ratios and means are display values"
    )]
    fn samples(&self) -> [Option<Sample>; METRICS.len()] {
        let normalized = self.attempt_history.is_some();
        let first = if normalized {
            match self.first_verdict {
                Some(preset_trial::FirstVerdict::Pass) => Some(true),
                Some(preset_trial::FirstVerdict::Fail) => Some(false),
                Some(preset_trial::FirstVerdict::NotRun) | None => None,
            }
        } else {
            self.attempts
                .first()
                .and_then(|row| row.state.as_ref())
                .and_then(State::first_pass)
        };
        let reflect = self.reflect.as_ref();
        let attempt_count = self.attempts.len();
        let wall = reflect.filter(|r| {
            self.has_complete_history()
                && r.attempts as usize == attempt_count
                && r.timed_attempts == r.attempts
        });
        let session = wall
            .and_then(|r| r.session.as_ref())
            .filter(|s| s.untimed_calls == 0);
        let usage: Option<Vec<&Usage>> = self
            .attempts
            .iter()
            .map(|row| row.sums.as_ref().filter(|s| normalized || s.messages > 0))
            .collect();
        let usage = usage.filter(|rows| {
            (if normalized {
                self.has_complete_history() && self.usage_complete == Some(true)
            } else {
                !rows.is_empty()
            }) && reflect.is_none_or(|r| r.attempts as usize <= attempt_count)
        });
        let priced = usage
            .as_ref()
            .filter(|rows| rows.iter().all(|s| s.unpriced_messages == 0));
        let eqv = priced.map(|rows| rows.iter().map(|s| s.eqv).sum::<f64>());
        let prompt_share = usage.as_ref().and_then(|rows| {
            let (read, prompt) = rows.iter().fold((0_u128, 0_u128), |(read, prompt), s| {
                let cached = u128::from(s.cache_read);
                (
                    read + cached,
                    prompt
                        + cached
                        + u128::from(s.input)
                        + u128::from(s.cache_write_5m)
                        + u128::from(s.cache_write_1h),
                )
            });
            Sample::percent(read as f64, prompt as f64)
        });
        let cache_cost_share = priced
            .and(reflect)
            .filter(|r| r.attempts as usize == attempt_count)
            .and_then(|r| r.tokens.as_ref())
            .and_then(|t| Sample::percent(t.cache_read_eqv as f64, t.eqv as f64));
        [
            first.map(|pass| Sample::mean(if pass { 100.0 } else { 0.0 })),
            wall.map(|r| Sample::mean(r.wall_ms as f64)),
            session.map(|s| Sample::mean(s.model_ms as f64)),
            session.map(|s| Sample::mean(s.tools_ms as f64)),
            eqv.map(Sample::mean),
            prompt_share,
            cache_cost_share,
        ]
    }
}

const METRICS: [&str; 7] = [
    "first_verdict_pass_percent",
    "wall_ms_per_card",
    "model_ms_per_card",
    "tool_wait_ms_per_card",
    "eqv_per_card",
    "cache_read_prompt_percent",
    "cache_read_eqv_percent",
];

/// A term of a mean (weight 1) or a pooled ratio (weight is the denominator).
#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    numerator: f64,
    weight: f64,
}

impl Sample {
    fn mean(value: f64) -> Self {
        Self {
            numerator: value,
            weight: 1.0,
        }
    }

    fn percent(part: f64, total: f64) -> Option<Self> {
        (total > 0.0).then_some(Self {
            numerator: 100.0 * part,
            weight: total,
        })
    }

    fn pooled(samples: impl Iterator<Item = Self>) -> Option<f64> {
        let sum = samples.fold(Self::default(), |acc, s| Self {
            numerator: acc.numerator + s.numerator,
            weight: acc.weight + s.weight,
        });
        (sum.weight > 0.0).then(|| sum.numerator / sum.weight)
    }
}

fn compare(mode: Comparison, mut baseline: Arm, mut comparison: Arm) -> Result<Value, String> {
    baseline.prepare()?;
    comparison.prepare()?;
    if baseline.run == comparison.run {
        return Err("captures must have distinct run labels".into());
    }
    if baseline.data_origin != comparison.data_origin {
        return Err("arms differ in data origin".into());
    }
    if baseline.variable != comparison.variable
        || (baseline.setting == comparison.setting) != matches!(mode, Comparison::Repeat)
    {
        return Err("repeat requires the same variable and setting; trial requires the same variable and a different setting".into());
    }
    // Mutant (`mutant_next_benchmark_accepts_incomparable_arms`): admit mismatched controls and cards.
    if !bosun_mutant::mutant!("mutant_next_benchmark_accepts_incomparable_arms") {
        if baseline.fixed != comparison.fixed {
            return Err("arms differ in fixed covariates".into());
        }
        if baseline
            .cards
            .iter()
            .map(|c| (&c.id, &c.shape))
            .ne(comparison.cards.iter().map(|c| (&c.id, &c.shape)))
        {
            return Err("arms differ in card IDs or shapes".into());
        }
    }
    let left: Vec<_> = baseline.cards.iter().map(Card::samples).collect();
    let right: Vec<_> = comparison.cards.iter().map(Card::samples).collect();
    let metrics: serde_json::Map<_, _> = METRICS
        .iter()
        .enumerate()
        .map(|(i, method)| {
            let left_samples = left.iter().map(|row| row[i]);
            let right_samples = right.iter().map(|row| row[i]);
            let paired = left_samples.clone().zip(right_samples.clone());
            let complete_pairs = paired.clone().filter_map(|(a, b)| a.zip(b));
            let paired_baseline = Sample::pooled(complete_pairs.clone().map(|(a, _)| a));
            let paired_comparison = Sample::pooled(complete_pairs.map(|(_, b)| b));
            let missing_pairs: Vec<_> = baseline
                .cards
                .iter()
                .zip(paired)
                .filter_map(|(card, (a, b))| (a.is_none() || b.is_none()).then_some(&card.id))
                .collect();
            (
                method.to_string(),
                json!({
                    "baseline": summarize_metric(&baseline, left_samples),
                    "comparison": summarize_metric(&comparison, right_samples),
                    "pairs": baseline.cards.len() - missing_pairs.len(),
                    "missing_pairs": missing_pairs,
                    "paired_baseline": paired_baseline,
                    "paired_comparison": paired_comparison,
                    "delta": paired_baseline.zip(paired_comparison).map(|(a, b)| b - a),
                }),
            )
        })
        .collect();
    let result = json!({
        "variable": baseline.variable,
        "baseline": counts(&baseline, &left),
        "comparison": counts(&comparison, &right),
        "metrics": metrics,
    });
    Ok(with_data_origin(result, baseline.data_origin))
}

fn with_data_origin(mut result: Value, origin: Option<DataOrigin>) -> Value {
    if let Some(origin) = origin {
        result["data_origin"] = json!(origin);
    }
    result
}

fn summarize_metric(arm: &Arm, samples: impl Iterator<Item = Option<Sample>> + Clone) -> Value {
    let missing: Vec<_> = arm
        .cards
        .iter()
        .zip(samples.clone())
        .filter_map(|(card, sample)| sample.is_none().then_some(&card.id))
        .collect();
    json!({
        "value": Sample::pooled(samples.flatten()),
        "samples": arm.cards.len() - missing.len(),
        "missing": missing,
    })
}

fn counts(arm: &Arm, samples: &[[Option<Sample>; METRICS.len()]]) -> Value {
    json!({
        "run": arm.run,
        "setting": arm.setting,
        "cards": arm.cards.len(),
        "reported_attempts": arm.cards.iter().map(|card| card.attempts.len()).sum::<usize>(),
        "reflected_attempts": arm.cards.iter().filter_map(|card| card.reflect.as_ref())
            .map(|reflect| u64::from(reflect.attempts)).sum::<u64>(),
        "timed_attempts": arm.cards.iter().filter_map(|card| card.reflect.as_ref())
            .map(|reflect| u64::from(reflect.timed_attempts)).sum::<u64>(),
        "first_verdict_passes": samples.iter().filter(|s| s[0].is_some_and(|p| p.numerator > 0.0)).count(),
    })
}

fn read<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    let file = fs::File::open(path).map_err(|e| format!("could not open {path}: {e}"))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|e| format!("invalid capture {path}: {e}"))
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let result = match args {
        [mode, baseline, comparison] if mode == "repeat" || mode == "trial" => {
            let mode = if mode == "repeat" {
                Comparison::Repeat
            } else {
                Comparison::Trial
            };
            compare(mode, read(baseline)?, read(comparison)?)?
        }
        [mode, study] if mode == "preset-trial" => preset_trial::compare(read(study)?)?,
        [mode, manifest, summaries, selection] if mode == "export" => {
            export::run(manifest, summaries, selection)?
        }
        _ => {
            return Err("usage: cargo xtask paired-run <repeat|trial> BASELINE COMPARISON\n       cargo xtask paired-run preset-trial STUDY\n       cargo xtask paired-run export MANIFEST SUMMARIES <baseline-1|baseline-2|candidate|preset-study>".into());
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
    );
    Ok(())
}

#[cfg(test)]
mod tests;
