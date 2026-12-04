//! Project local, normalized report numbers into the existing paired-run inputs.
//!
//! The manifest declares the only permitted run, card and factor combinations. The export
//! verifies the independently recorded fingerprints and projects typed fields only.

use std::collections::{BTreeMap, btree_map::Entry};
use std::fs::File;
use std::io::BufReader;

use serde::{Deserialize, Deserializer, de};
use serde_json::Value;

use super::preset_trial::{FirstVerdict, Study, TaskClass};
use super::{Arm, Attempt, AttemptHistory, Card, Covariates, DataOrigin, Reflection, State, Usage};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Label(String);

impl<'de> Deserialize<'de> for Label {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        let valid = value.len() <= 48
            && value.strip_prefix("syn-").is_some_and(|tail| {
                tail.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && tail
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
        valid
            .then_some(Self(value))
            .ok_or_else(|| de::Error::custom("invalid synthetic label"))
    }
}

#[derive(PartialEq, Eq)]
struct Fingerprint(String);

impl<'de> Deserialize<'de> for Fingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        let valid = value.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        valid
            .then_some(Self(value))
            .ok_or_else(|| de::Error::custom("invalid fingerprint"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Provider {
    Claude,
    Codex,
    Agy,
}

impl Provider {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Controls {
    cache: Fingerprint,
    fallback: Fingerprint,
    permissions: Fingerprint,
    prices: Fingerprint,
    prompt: Fingerprint,
    runner: Fingerprint,
    speed: Fingerprint,
    verdict: Fingerprint,
}

impl Controls {
    fn capture(&self) -> BTreeMap<String, String> {
        [
            ("cache", &self.cache),
            ("fallback", &self.fallback),
            ("permissions", &self.permissions),
            ("prices", &self.prices),
            ("prompt", &self.prompt),
            ("runner", &self.runner),
            ("speed", &self.speed),
            ("verdict", &self.verdict),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.0.clone()))
        .collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixed {
    base: Fingerprint,
    provider: Provider,
    model: Label,
    effort: Label,
    reference_model: Label,
    profile: Fingerprint,
    controls: Controls,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PresetAxis {
    Model,
    Effort,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Factor {
    ToolOutput {
        baseline: Fingerprint,
        candidate: Fingerprint,
    },
    Preset {
        axis: PresetAxis,
        minimum_pairs: usize,
        baseline: Fingerprint,
        candidate: Fingerprint,
        baseline_preset: Label,
        candidate_preset: Label,
        candidate_setting: Label,
        candidate_profile: Fingerprint,
        tool_output: Fingerprint,
    },
}

impl Factor {
    fn fingerprint(&self, trial: bool) -> &Fingerprint {
        let (Self::ToolOutput {
            baseline,
            candidate,
        }
        | Self::Preset {
            baseline,
            candidate,
            ..
        }) = self;
        if trial { candidate } else { baseline }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedCard {
    id: Label,
    fixture: Fingerprint,
    verdict: Fingerprint,
    task_class: TaskClass,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    data_origin: DataOrigin,
    baseline_runs: [Label; 2],
    candidate_run: Label,
    fixed: Fixed,
    factor: Factor,
    cards: Vec<PlannedCard>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Summary {
    run: Label,
    card: Label,
    fixture: Fingerprint,
    verdict: Fingerprint,
    factor: Fingerprint,
    attempt_history: AttemptHistory,
    attempts: Vec<ReportAttempt>,
    reflect: Option<Reflection>,
    first_verdict: Option<FirstVerdict>,
    verified: Option<bool>,
    usage_complete: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportAttempt {
    number: u32,
    profiles: Vec<Fingerprint>,
    factor: Fingerprint,
    state: Option<State>,
    sums: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Summaries {
    samples: Vec<Summary>,
}

#[derive(Deserialize)]
struct UncheckedSummaries {
    samples: Vec<Summary>,
}

impl Manifest {
    fn validate(&self) -> Result<(), String> {
        let [first, second] = &self.baseline_runs;
        if first == second || first == &self.candidate_run || second == &self.candidate_run {
            return Err("manifest needs three distinct run labels".into());
        }
        if self.factor.fingerprint(false) == self.factor.fingerprint(true) {
            return Err(
                "manifest factor fingerprints must differ between baseline and candidate".into(),
            );
        }
        let class = self
            .cards
            .first()
            .ok_or("manifest needs a card roster")?
            .task_class;
        if let Factor::Preset {
            axis,
            minimum_pairs,
            baseline_preset,
            candidate_preset,
            candidate_setting,
            candidate_profile,
            ..
        } = &self.factor
        {
            if *minimum_pairs == 0 {
                return Err("preset trial minimum_pairs must be positive".into());
            }
            if matches!(self.fixed.provider, Provider::Agy)
                || self.cards.iter().any(|card| card.task_class != class)
            {
                return Err("preset export needs Claude or Codex and one task class".into());
            }
            let baseline_setting = match axis {
                PresetAxis::Model => &self.fixed.model,
                PresetAxis::Effort => &self.fixed.effort,
            };
            if baseline_preset == candidate_preset
                || baseline_setting == candidate_setting
                || &self.fixed.profile == candidate_profile
            {
                return Err("preset export needs distinct presets, settings and profiles".into());
            }
        }
        Ok(())
    }

    fn profile(&self, trial: bool) -> &Fingerprint {
        match (&self.factor, trial) {
            (
                Factor::Preset {
                    candidate_profile, ..
                },
                true,
            ) => candidate_profile,
            _ => &self.fixed.profile,
        }
    }

    fn arm(&self, run: &Label, trial: bool, cards: Vec<Card>) -> Arm {
        let mut fixed = Covariates {
            base: self.fixed.base.0.clone(),
            provider: self.fixed.provider.as_str().into(),
            model: self.fixed.model.0.clone(),
            effort: self.fixed.effort.0.clone(),
            reference_model: self.fixed.reference_model.0.clone(),
            controls: self.fixed.controls.capture(),
        };
        let (variable, setting, preset) = match &self.factor {
            Factor::ToolOutput { .. } => {
                fixed
                    .controls
                    .insert("execution_profile".into(), self.fixed.profile.0.clone());
                (
                    "tool-output",
                    self.factor.fingerprint(trial).0.clone(),
                    None,
                )
            }
            Factor::Preset {
                axis,
                baseline_preset,
                candidate_preset,
                candidate_setting,
                tool_output,
                ..
            } => {
                fixed
                    .controls
                    .insert("tool_output".into(), tool_output.0.clone());
                let (variable, setting) = match axis {
                    PresetAxis::Model => ("model", &mut fixed.model),
                    PresetAxis::Effort => ("effort", &mut fixed.effort),
                };
                let preset = if trial {
                    setting.clone_from(&candidate_setting.0);
                    candidate_preset
                } else {
                    baseline_preset
                };
                (variable, setting.clone(), Some(preset.0.clone()))
            }
        };
        Arm {
            data_origin: Some(self.data_origin),
            run: run.0.clone(),
            fixed,
            variable: variable.into(),
            setting,
            preset,
            cards,
        }
    }

    fn export(&self, summaries: Vec<Summary>) -> Result<[Arm; 3], String> {
        self.validate()?;
        let mut roster = BTreeMap::new();
        for card in &self.cards {
            if roster.insert(&card.id, card).is_some() {
                return Err(format!("manifest repeats card {}", card.id.0));
            }
        }
        let [first, second] = &self.baseline_runs;
        let runs = [first, second, &self.candidate_run];
        let mut arms = [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
        for (index, summary) in summaries.into_iter().enumerate() {
            let slot = index + 1;
            let arm = runs
                .iter()
                .position(|&run| run == &summary.run)
                .ok_or_else(|| format!("sample {slot}: unplanned run"))?;
            let planned = roster
                .get(&summary.card)
                .ok_or_else(|| format!("sample {slot}: unplanned card"))?;
            let entry = arms[arm].entry(&planned.id);
            let Entry::Vacant(entry) = entry else {
                return Err(format!("sample {slot}: duplicate run and card"));
            };
            let trial = arm == 2;
            let card = summary
                .into_card(planned, self.profile(trial), self.factor.fingerprint(trial))
                .map_err(|error| format!("sample {slot}: {error}"))?;
            entry.insert(card);
        }
        for (run, cards) in runs.iter().zip(&arms) {
            if let Some(card) = roster.keys().find(|card| !cards.contains_key(*card)) {
                return Err(format!("run {}: missing sample for {}", run.0, card.0));
            }
        }
        let [first_cards, second_cards, candidate_cards] = arms;
        Ok([
            self.arm(first, false, first_cards.into_values().collect()),
            self.arm(second, false, second_cards.into_values().collect()),
            self.arm(
                &self.candidate_run,
                true,
                candidate_cards.into_values().collect(),
            ),
        ])
    }
}

impl Summary {
    fn into_card(
        self,
        planned: &PlannedCard,
        profile: &Fingerprint,
        factor: &Fingerprint,
    ) -> Result<Card, String> {
        if self.fixture != planned.fixture {
            return Err("fixture fingerprint mismatch".into());
        }
        if self.verdict != planned.verdict {
            return Err("verdict fingerprint mismatch".into());
        }
        if &self.factor != factor {
            return Err("factor fingerprint mismatch".into());
        }
        let mut attempts = self
            .attempts
            .into_iter()
            .map(|attempt| {
                let number = attempt.number;
                attempt
                    .project(profile, factor)
                    .map_err(|error| format!("attempt {number}: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        attempts.sort_by_key(|attempt| attempt.number);
        let card = Card {
            id: self.card.0,
            shape: format!("{}+{}", planned.fixture.0, planned.verdict.0),
            reflect: self.reflect,
            attempts,
            task_class: Some(planned.task_class),
            first_verdict: self.first_verdict,
            verified: self.verified,
            usage_complete: self.usage_complete,
            attempt_history: Some(self.attempt_history),
        };
        card.validate()?;
        if card.has_complete_history()
            && card
                .reflect
                .as_ref()
                .is_some_and(|r| r.attempts as usize > card.attempts.len())
        {
            return Err("reflect counts more attempts than the declared complete history".into());
        }
        Ok(card)
    }
}

impl ReportAttempt {
    fn project(
        self,
        expected_profile: &Fingerprint,
        expected_factor: &Fingerprint,
    ) -> Result<Attempt, &'static str> {
        if self.profiles.windows(2).any(|pair| pair[0] != pair[1]) {
            return Err("mixed execution profiles");
        }
        if self
            .profiles
            .first()
            .is_some_and(|profile| profile != expected_profile)
        {
            return Err("execution profile fingerprint mismatch");
        }
        if &self.factor != expected_factor {
            return Err("attempt factor fingerprint mismatch");
        }
        if let Some(sums) = &self.sums {
            if self.profiles.is_empty() && sums.messages > 0 {
                return Err("usage without a recorded execution profile");
            }
            if sums.messages == 0
                && (sums.input > 0
                    || sums.cache_read > 0
                    || sums.cache_write_5m > 0
                    || sums.cache_write_1h > 0
                    || sums.eqv != 0.0)
            {
                return Err("nonzero usage with no recorded messages");
            }
        }
        let mut sums = self.sums;
        // Mutant (`mutant_next_trial_export_drops_failed_cost`): erase failed and unfinished spend.
        if bosun_mutant::mutant!("mutant_next_trial_export_drops_failed_cost")
            && !matches!(self.state, Some(State::Pass | State::Flaky))
            && let Some(usage) = &mut sums
        {
            usage.eqv = 0.0;
        }
        Ok(Attempt {
            number: self.number,
            state: self.state,
            sums,
        })
    }
}

fn read<T: de::DeserializeOwned>(path: &str, kind: &str) -> Result<T, String> {
    let file =
        File::open(path).map_err(|error| format!("cannot open {kind}: {:?}", error.kind()))?;
    serde_json::from_reader(BufReader::new(file)).map_err(|error| {
        // Serde diagnostics may include arbitrary keys and values from the source.
        format!(
            "invalid {kind} at line {}, column {}",
            error.line(),
            error.column()
        )
    })
}

pub(super) fn run(manifest: &str, summaries: &str, selection: &str) -> Result<Value, String> {
    let manifest: Manifest = read(manifest, "trial manifest")?;
    // Mutant (`mutant_next_trial_export_admits_raw_metadata`): allow arbitrary report envelope keys.
    let samples = if bosun_mutant::mutant!("mutant_next_trial_export_admits_raw_metadata") {
        read::<UncheckedSummaries>(summaries, "report summaries")?.samples
    } else {
        read::<Summaries>(summaries, "report summaries")?.samples
    };
    let [first, second, candidate] = manifest.export(samples)?;
    let value = match selection {
        "baseline-1" => serde_json::to_value(first),
        "baseline-2" => serde_json::to_value(second),
        "candidate" => serde_json::to_value(candidate),
        "preset-study" => {
            let Factor::Preset { minimum_pairs, .. } = manifest.factor else {
                return Err("preset-study needs a model or effort trial manifest".into());
            };
            serde_json::to_value(Study {
                minimum_pairs,
                baselines: [first, second],
                candidate,
            })
        }
        _ => {
            return Err(
                "export selection must be baseline-1, baseline-2, candidate or preset-study".into(),
            );
        }
    };
    value.map_err(|_| "could not encode paired-run input".into())
}

#[cfg(test)]
mod tests;
