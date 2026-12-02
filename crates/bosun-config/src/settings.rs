//! Effective settings of a card, with the source of each value.
//!
//! | Setting | Precedence, highest first |
//! | --- | --- |
//! | `preset` | The card's preset label, then `repo.<name>.preset`, then the identity's explicit `default_preset` for repos without a raw model. Without an explicit identity default, `medium` applies if defined. |
//! | `provider` | The selected preset's `provider`, then the card's `runner`, then `claude`. An incompatible card `runner` bypasses an inherited explicit identity default. |
//! | `model` | The card's `model`, then the selected preset's `model` (or `repo.<name>.model` when no preset applies), then none. |
//! | `effort` | The card's `effort`, then the selected preset's `effort`, then `repo.<name>.effort`, then none. |
//! | `fallback` | The resolved settings come first, then `repo.<name>.fallback` for cards without a preset label when the key is set, otherwise the selected preset's list. A card with `model` or `runner` uses only the first candidate. Each fallback supplies its own provider and model, and uses the same effort precedence with its own `effort`. The fallbacks' lists are ignored. |
//! | `verdict-timeout` | The card's `verdict-timeout`, then `repo.<name>.verdict.timeout` (including its parsed default). |
//! | `budget.eqv` | The card's `budget.eqv`, then `repo.<name>.budget.eqv`, then `[budget] item_eqv`, then none. |
//! | `budget.wall` | The card's `budget.wall`, then `repo.<name>.budget.wall`, then `[budget] item_wall_clock`, then none. |
//! | `landing` | `repo.<name>.landing.mode` (including its parsed default). |

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::time::Duration;

use crate::{Budget, Identity, LandingMode, Preset, Repo, read::DURATION_UNITS};

/// The provider when neither a preset nor the card names one.
pub const DEFAULT_PROVIDER: &str = "claude";

/// The keys supplied by the card. The caller finds its one preset label among its labels.
#[derive(Debug, Clone, Copy, Default)]
pub struct CardKeys<'a> {
    pub preset_label: Option<&'a str>,
    pub runner: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub verdict_timeout: Option<Duration>,
    pub budget_eqv: Option<u64>,
    pub budget_wall: Option<Duration>,
}

/// The configuration the caller resolves a card against.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub repo_name: &'a str,
    pub repo: &'a Repo,
    pub identity_name: &'a str,
    pub presets: &'a BTreeMap<String, Preset>,
    pub default_preset: Option<&'a str>,
    pub budget: &'a Budget,
}

/// How a preset was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Label,
    Repo(String),
    IdentityDefault,
    Fallback,
}

/// The card or configuration entry that supplied a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Card {
        key: &'static str,
    },
    Preset {
        identity: String,
        label: String,
        /// The key within the preset, or `None` for the preset itself.
        key: Option<&'static str>,
        picked: Picked,
    },
    PresetFallback {
        identity: String,
        label: String,
    },
    Repo {
        repo: String,
        key: &'static str,
    },
    Global {
        key: &'static str,
    },
    Default,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Card { key } => write!(f, "the card's `{key}`"),
            Self::Preset {
                identity,
                label,
                key,
                picked,
            } => {
                write!(f, "`identity.{identity}.preset.{label}")?;
                if let Some(key) = key {
                    write!(f, ".{key}")?;
                }
                match picked {
                    Picked::Label => f.write_str("` (the card's label)"),
                    Picked::Repo(repo) => write!(f, "` (`repo.{repo}.preset`)"),
                    Picked::IdentityDefault => {
                        write!(f, "` (`identity.{identity}.default_preset`)")
                    }
                    Picked::Fallback => f.write_str("` (no preset label)"),
                }
            }
            Self::PresetFallback { identity, label } => {
                write!(f, "`identity.{identity}.preset.{label}.fallback`")
            }
            Self::Repo { repo, key } => write!(f, "`repo.{repo}.{key}`"),
            Self::Global { key } => write!(f, "`[budget] {key}`"),
            Self::Default => f.write_str("the default"),
        }
    }
}

/// An effective value and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting<T> {
    pub value: T,
    pub source: Source,
}

impl<T> Setting<T> {
    fn new(value: T, source: Source) -> Self {
        Self { value, source }
    }

    fn row(
        &self,
        key: &'static str,
        text: impl FnOnce(&T) -> Option<String>,
    ) -> (&'static str, Option<String>, String) {
        (key, text(&self.value), self.source.to_string())
    }
}

fn optional<T>(setting: Option<Setting<T>>) -> Setting<Option<T>> {
    match setting {
        Some(Setting { value, source }) => Setting::new(Some(value), source),
        None => Setting::new(None, Source::Default),
    }
}

/// The settings resolved for one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub preset: Option<Setting<String>>,
    pub provider: Setting<String>,
    pub model: Setting<Option<String>>,
    pub effort: Setting<Option<String>>,
    /// The resolved settings first, followed by any fallback presets in order.
    pub candidates: Vec<Candidate>,
    fallback_source: Option<Source>,
    fallback_pin: Option<&'static str>,
    pub verdict_timeout: Setting<Duration>,
    pub budget_eqv: Setting<Option<u64>>,
    pub budget_wall: Setting<Option<Duration>>,
    pub landing: Setting<LandingMode>,
}

/// The provider, model and effort that one candidate would run with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub preset: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// The candidate to use and the indices passed over because they were held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub index: usize,
    pub held: Vec<usize>,
}

pub(crate) fn default_preset<'a>(
    presets: &'a BTreeMap<String, Preset>,
    explicit: Option<&str>,
    raw_model: bool,
) -> Option<(&'a str, &'a Preset, Picked)> {
    let (label, picked) = match explicit {
        Some(_) if raw_model => return None,
        Some(label) => (label, Picked::IdentityDefault),
        None => {
            // Mutant (`mutant_loop_preset_no_medium`): the `medium` fallback is skipped.
            if bosun_mutant::mutant!("mutant_loop_preset_no_medium") {
                return None;
            }
            ("medium", Picked::Fallback)
        }
    };
    presets
        .get_key_value(label)
        .map(|(label, preset)| (label.as_str(), preset, picked))
}

impl Identity {
    /// The baseline preset for an inheriting repository, with its selection source.
    #[must_use]
    pub fn model_default(&self, name: &str) -> Option<Setting<String>> {
        let (label, _, picked) =
            default_preset(&self.presets, self.default_preset.as_deref(), false)?;
        Some(Setting::new(
            label.to_owned(),
            preset_source(name, label, &picked, None),
        ))
    }
}

fn chosen_preset<'a>(
    place: &Place<'a>,
    card: &CardKeys<'_>,
) -> Option<(&'a str, &'a Preset, Picked)> {
    // Mutant (`mutant_loop_preset_label_ignored`): the card's preset label is ignored.
    let label = card
        .preset_label
        .filter(|_| !bosun_mutant::mutant!("mutant_loop_preset_label_ignored"));
    label
        .and_then(|label| place.presets.get_key_value(label))
        .map(|(label, preset)| (label.as_str(), preset, Picked::Label))
        .or_else(|| {
            // Mutant (`mutant_follow_identity_default_overrides_repo`): the shared preset
            // displaces both forms of repository model policy.
            if bosun_mutant::mutant!("mutant_follow_identity_default_overrides_repo")
                && place.default_preset.is_some()
            {
                return default_preset(place.presets, place.default_preset, false);
            }
            // Mutant (`mutant_settings_repo_preset_ignored`): the repository's preset is skipped.
            let label = place
                .repo
                .preset
                .as_deref()
                .filter(|_| !bosun_mutant::mutant!("mutant_settings_repo_preset_ignored"))?;
            let preset = place.presets.get(label)?;
            Some((label, preset, Picked::Repo(place.repo_name.to_owned())))
        })
        .or_else(|| {
            default_preset(
                place.presets,
                place.default_preset,
                place.repo.model.is_some(),
            )
            .filter(|(_, preset, picked)| {
                // A card's explicit runner may opt out of an incompatible shared default.
                !matches!(picked, Picked::IdentityDefault)
                    || card.runner.is_none_or(|runner| runner == preset.provider)
            })
        })
}

fn preset_source(
    identity: &str,
    label: &str,
    picked: &Picked,
    key: Option<&'static str>,
) -> Source {
    // Mutant (`mutant_settings_source_of_preset_as_card`): a preset key names the card.
    if let Some(key) = key
        && bosun_mutant::mutant!("mutant_settings_source_of_preset_as_card")
    {
        return Source::Card { key };
    }
    Source::Preset {
        identity: identity.to_owned(),
        label: label.to_owned(),
        key,
        picked: picked.clone(),
    }
}

fn preset_fallback<'a>(
    place: &Place<'a>,
    label: &str,
    preset: &'a Preset,
    picked: &Picked,
) -> (&'a [String], Option<Source>) {
    // Mutant (`mutant_run_model_fallback_overrides_card`): the repository's list wins over a label.
    let follows_repo = !matches!(picked, Picked::Label)
        || bosun_mutant::mutant!("mutant_run_model_fallback_overrides_card");
    // Mutant (`mutant_run_model_fallback_ignores_repo`): the repository's list is never used.
    if follows_repo
        && !bosun_mutant::mutant!("mutant_run_model_fallback_ignores_repo")
        && let Some(entries) = &place.repo.fallback
    {
        return (
            entries,
            Some(Source::Repo {
                repo: place.repo_name.to_owned(),
                key: "fallback",
            }),
        );
    }

    let source = (!preset.fallback.is_empty()).then(|| Source::PresetFallback {
        identity: place.identity_name.to_owned(),
        label: label.to_owned(),
    });
    (&preset.fallback, source)
}

/// Resolves each setting against the supplied card and configuration.
#[must_use]
pub fn resolve(place: &Place<'_>, card: &CardKeys<'_>) -> Settings {
    let repo_source = |key| Source::Repo {
        repo: place.repo_name.to_owned(),
        key,
    };
    let card_text =
        |value: Option<&str>, key| value.map(|s| Setting::new(s.to_owned(), Source::Card { key }));
    let repo_effort = || {
        place
            .repo
            .effort
            .clone()
            .map(|s| Setting::new(s, repo_source("effort")))
    };
    let (preset, provider, model, effort, (fallbacks, fallback_source)) =
        if let Some((label, preset, picked)) = chosen_preset(place, card) {
            let source = |key| preset_source(place.identity_name, label, &picked, key);
            // Mutant (`mutant_loop_preset_card_key_ignored`): the preset's model wins over the card's.
            let card_model = card
                .model
                .filter(|_| !bosun_mutant::mutant!("mutant_loop_preset_card_key_ignored"));
            (
                Some(Setting::new(label.to_owned(), source(None))),
                Setting::new(preset.provider.clone(), source(Some("provider"))),
                card_text(card_model, "model")
                    .or_else(|| Some(Setting::new(preset.model.clone(), source(Some("model"))))),
                card_text(card.effort, "effort")
                    .or_else(|| {
                        preset
                            .effort
                            .clone()
                            .map(|s| Setting::new(s, source(Some("effort"))))
                    })
                    .or_else(repo_effort),
                preset_fallback(place, label, preset, &picked),
            )
        } else {
            // Mutant (`mutant_runner_no_default_model`): the repository's default is not passed.
            let repo_model = place
                .repo
                .model
                .as_ref()
                .filter(|_| !bosun_mutant::mutant!("mutant_runner_no_default_model"));
            // Mutant (`mutant_runner_card_effort_ignored`): the card's key is ignored.
            let card_effort = card
                .effort
                .filter(|_| !bosun_mutant::mutant!("mutant_runner_card_effort_ignored"));
            // Mutant (`mutant_runner_effort_default_medium`): `medium` when neither names one.
            let default_effort = bosun_mutant::mutant!("mutant_runner_effort_default_medium")
                .then(|| Setting::new("medium".to_owned(), Source::Default));
            (
                None,
                card_text(card.runner, "runner")
                    .unwrap_or_else(|| Setting::new(DEFAULT_PROVIDER.to_owned(), Source::Default)),
                card_text(card.model, "model")
                    .or_else(|| repo_model.map(|s| Setting::new(s.clone(), repo_source("model")))),
                card_text(card_effort, "effort")
                    .or_else(repo_effort)
                    .or(default_effort),
                ([].as_slice(), None),
            )
        };

    // Mutant (`mutant_settings_card_timeout_ignored`): the repository's timeout wins.
    let card_timeout = card
        .verdict_timeout
        .filter(|_| !bosun_mutant::mutant!("mutant_settings_card_timeout_ignored"));
    let card_timeout_source = Source::Card {
        key: "verdict-timeout",
    };
    let verdict_timeout = card_timeout.map_or_else(
        || Setting::new(place.repo.verdict.timeout, repo_source("verdict.timeout")),
        |value| Setting::new(value, card_timeout_source),
    );

    // Mutant (`mutant_settings_repo_budget_ignored`): the repository's caps are skipped.
    let repo_budget = place
        .repo
        .budget
        .filter(|_| !bosun_mutant::mutant!("mutant_settings_repo_budget_ignored"))
        .unwrap_or_default();
    Settings {
        preset,
        provider,
        model: optional(model),
        effort: optional(effort),
        candidates: Vec::new(),
        fallback_source,
        fallback_pin: None,
        verdict_timeout,
        budget_eqv: cap(
            card.budget_eqv,
            repo_budget.eqv,
            place.budget.item_eqv,
            place.repo_name,
            "budget.eqv",
            "item_eqv",
        ),
        budget_wall: cap(
            card.budget_wall,
            repo_budget.wall,
            place.budget.item_wall_clock,
            place.repo_name,
            "budget.wall",
            "item_wall_clock",
        ),
        landing: Setting::new(place.repo.landing.mode, repo_source("landing.mode")),
    }
    .with_candidates(place, card, fallbacks)
}

fn cap<T>(
    card: Option<T>,
    repo: Option<T>,
    global: Option<T>,
    repo_name: &str,
    key: &'static str,
    global_key: &'static str,
) -> Setting<Option<T>> {
    let card = card.map(|value| Setting::new(value, Source::Card { key }));
    let repo = || {
        repo.map(|value| {
            Setting::new(
                value,
                Source::Repo {
                    repo: repo_name.to_owned(),
                    key,
                },
            )
        })
    };
    let global = global.map(|value| Setting::new(value, Source::Global { key: global_key }));
    // Mutant (`mutant_settings_card_budget_ignored`): the global caps win over the card's.
    optional(
        if bosun_mutant::mutant!("mutant_settings_card_budget_ignored") {
            global.or_else(repo).or(card)
        } else {
            card.or_else(repo).or(global)
        },
    )
}

impl Settings {
    fn with_candidates(
        mut self,
        place: &Place<'_>,
        card: &CardKeys<'_>,
        labels: &[String],
    ) -> Self {
        self.candidates.push(Candidate {
            preset: self.preset.as_ref().map(|setting| setting.value.clone()),
            provider: self.provider.value.clone(),
            model: self.model.value.clone(),
            effort: self.effort.value.clone(),
        });
        // Mutant (`mutant_chain_pinned_card_falls_back`): naming a model still allows fallbacks.
        self.fallback_pin = (card.model.is_some()
            && !bosun_mutant::mutant!("mutant_chain_pinned_card_falls_back"))
        .then_some("model")
        .or(card.runner.map(|_| "runner"));
        if self.fallback_pin.is_some() {
            return self;
        }

        let candidate = |label: &str, preset: &Preset| Candidate {
            preset: Some(label.to_owned()),
            provider: preset.provider.clone(),
            model: Some(preset.model.clone()),
            effort: card
                .effort
                .or(preset.effort.as_deref())
                .or(place.repo.effort.as_deref())
                .map(str::to_owned),
        };
        for label in labels {
            let Some(fallback) = place.presets.get(label) else {
                continue;
            };
            self.candidates.push(candidate(label, fallback));
            // Mutant (`mutant_chain_transitive`): the fallback's own list is followed too.
            if bosun_mutant::mutant!("mutant_chain_transitive") {
                self.candidates
                    .extend(fallback.fallback.iter().filter_map(|label| {
                        let preset = place.presets.get(label)?;
                        Some(candidate(label, preset))
                    }));
            }
        }
        self
    }

    /// Chooses the first free candidate. If all are held, the card waits on the first.
    #[must_use]
    pub fn choose(&self, free: &dyn Fn(&Candidate) -> bool) -> Choice {
        let mut held = Vec::new();
        for (index, candidate) in self.candidates.iter().enumerate() {
            if free(candidate) {
                // Mutant (`mutant_chain_choose_first_always`): always choose index zero.
                let index = if bosun_mutant::mutant!("mutant_chain_choose_first_always") {
                    0
                } else {
                    index
                };
                return Choice { index, held };
            }
            held.push(index);
        }
        Choice { index: 0, held }
    }

    /// Whether a fallback list applies before card pins and runner availability are considered.
    #[must_use]
    pub fn has_configured_fallback(&self) -> bool {
        self.fallback_source.is_some()
    }

    /// Where the ordered fallback list was configured, if one applies.
    #[must_use]
    pub fn fallback_source(&self) -> Option<&Source> {
        self.fallback_source.as_ref()
    }

    /// The settings in display order, as a key, an optional value and a source.
    #[must_use]
    pub fn rows(&self) -> Vec<(&'static str, Option<String>, String)> {
        let preset = self.preset.as_ref().map_or_else(
            || ("preset", None, Source::Default.to_string()),
            |setting| setting.row("preset", |value| Some(value.clone())),
        );
        let mut rows = vec![
            preset,
            self.provider.row("provider", |value| Some(value.clone())),
            self.model.row("model", Clone::clone),
            self.effort.row("effort", Clone::clone),
        ];
        if let Some(key) = self.fallback_pin {
            rows.push(("fallback", None, Source::Card { key }.to_string()));
        } else if let Some(source) = &self.fallback_source
            && (self.candidates.len() > 1 || matches!(source, Source::Repo { .. }))
        {
            let values: Vec<_> = self
                .candidates
                .iter()
                .skip(1)
                .filter_map(|candidate| {
                    Some(format!(
                        "{} ({}, {})",
                        candidate.preset.as_deref()?,
                        candidate.provider,
                        candidate.model.as_deref()?
                    ))
                })
                .collect();
            rows.push((
                "fallback",
                (!values.is_empty()).then(|| values.join(", ")),
                source.to_string(),
            ));
        }
        rows.extend([
            self.verdict_timeout
                .row("verdict-timeout", |&value| Some(duration_text(value))),
            self.budget_eqv
                .row("budget.eqv", |value| value.map(|eqv| eqv.to_string())),
            self.budget_wall
                .row("budget.wall", |value| value.map(duration_text)),
            self.landing.row("landing", |value| {
                Some(
                    match value {
                        LandingMode::Local => "local",
                        LandingMode::Merge => "merge",
                        LandingMode::Pr => "pr",
                    }
                    .to_owned(),
                )
            }),
        ]);
        rows
    }
}

fn duration_text(duration: Duration) -> String {
    let mut seconds = duration.as_secs();
    if seconds == 0 {
        return "0s".to_owned();
    }
    let mut text = String::new();
    for &(unit, width) in DURATION_UNITS.iter().rev() {
        let count = seconds / width;
        if count > 0 {
            write!(text, "{count}{unit}").expect("writing to a String cannot fail");
            seconds %= width;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{Config, Disk, DiskProbe, parse};

    struct Local;

    impl DiskProbe for Local {
        fn probe(&self, _: &Path) -> Disk {
            Disk::Local
        }
    }

    const MEDIUM: &str = "
[identity.test.preset.medium]
provider = 'claude'
model = 'sonnet'
effort = 'medium'
";
    const HIGH: &str = "
[identity.test.preset.high]
provider = 'codex'
model = 'gpt-test'
";
    const REPO_KEYS: &str = "model = 'opus'\neffort = 'low'\nverdict = { timeout = '20m' }\n";
    const EQV: &str = "[budget]\nitem_eqv = 5_000_000\n";
    const ROOT: &str = if cfg!(windows) {
        "C:/bosun-test"
    } else {
        "/bosun-test"
    };

    fn config(presets: &str, repo_keys: &str, rest: &str) -> Config {
        parse(
            &format!(
                "[identity.test]\nclaude_config_dir = '{ROOT}/claude'\n\
                 database = '{ROOT}/state/test.db'\ncodex_home = '{ROOT}/codex'\n\
                 {presets}\n[repo.demo]\npath = '{ROOT}/demo'\nidentity = 'test'\n\
                 {repo_keys}\n{rest}"
            ),
            &Local,
        )
        .unwrap()
    }

    fn place<'a>(config: &'a Config, repo_name: &'a str) -> Place<'a> {
        Place {
            repo_name,
            repo: &config.repos[repo_name],
            identity_name: "test",
            presets: &config.identities["test"].presets,
            default_preset: config.identities["test"].default_preset.as_deref(),
            budget: &config.budget,
        }
    }

    fn settings(config: &Config, card: CardKeys<'_>) -> Settings {
        resolve(&place(config, "demo"), &card)
    }

    fn fallback_config() -> Config {
        fallback_config_with("effort = 'low'\n", "")
    }

    fn fallback_config_with(repo_keys: &str, rest: &str) -> Config {
        config(
            &format!(
                "[identity.test.preset.night]\nprovider = 'codex'\nmodel = 'gpt-test'\n\
                 effort = 'xhigh'\nfallback = ['deep', 'medium']\n\
                 [identity.test.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n\
                 fallback = ['night']\n{MEDIUM}"
            ),
            repo_keys,
            rest,
        )
    }

    fn night_card() -> CardKeys<'static> {
        CardKeys {
            preset_label: Some("night"),
            ..CardKeys::default()
        }
    }

    #[test]
    fn repo_model_priority_replaces_fallbacks_in_repository_order() {
        let config = fallback_config_with(
            "preset = 'night'\nfallback = ['medium', 'deep']\neffort = 'low'\n",
            &format!(
                "[repo.other]\npath = '{ROOT}/other'\nidentity = 'test'\n\
                 preset = 'night'\nfallback = ['deep', 'medium']\n\
                 [repo.inherits]\npath = '{ROOT}/inherits'\nidentity = 'test'\npreset = 'night'\n\
                 [repo.disabled]\npath = '{ROOT}/disabled'\nidentity = 'test'\n\
                 preset = 'night'\nfallback = []\n\
                 [repo.implicit]\npath = '{ROOT}/implicit'\nidentity = 'test'\nfallback = ['deep']\n"
            ),
        );
        let card = CardKeys::default();
        for (repo, labels, source) in [
            (
                "demo",
                &["night", "medium", "deep"][..],
                "`repo.demo.fallback`",
            ),
            (
                "other",
                &["night", "deep", "medium"][..],
                "`repo.other.fallback`",
            ),
            (
                "inherits",
                &["night", "deep", "medium"][..],
                "`identity.test.preset.night.fallback`",
            ),
            ("disabled", &["night"][..], "`repo.disabled.fallback`"),
            (
                "implicit",
                &["medium", "deep"][..],
                "`repo.implicit.fallback`",
            ),
        ] {
            let resolved = resolve(&place(&config, repo), &card);
            let candidates: Vec<_> = resolved
                .candidates
                .iter()
                .map(|candidate| candidate.preset.as_deref().unwrap())
                .collect();
            assert_eq!(candidates, labels, "{repo}");
            let (key, value, actual_source) = &resolved.rows()[4];
            assert_eq!(
                (*key, actual_source.as_str()),
                ("fallback", source),
                "{repo}"
            );
            assert_eq!(value.is_none(), repo == "disabled", "{repo}");
        }

        let resolved = settings(&config, card);
        let choice = resolved.choose(&|candidate| candidate.provider != "codex");
        assert_eq!(choice.held, [0]);
        assert_eq!(
            resolved.candidates[choice.index].model.as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            resolved.rows()[4].1.as_deref(),
            Some("medium (claude, sonnet), deep (claude, opus)")
        );
    }

    #[test]
    fn repo_model_priority_keeps_card_labels_and_pins_in_control() {
        let config = fallback_config_with("preset = 'night'\nfallback = ['medium']\n", "");
        for (label, expected, source) in [
            (
                "night",
                &["night", "deep", "medium"][..],
                "`identity.test.preset.night.fallback`",
            ),
            (
                "deep",
                &["deep", "night"][..],
                "`identity.test.preset.deep.fallback`",
            ),
        ] {
            let resolved = settings(
                &config,
                CardKeys {
                    preset_label: Some(label),
                    ..CardKeys::default()
                },
            );
            let candidates: Vec<_> = resolved
                .candidates
                .iter()
                .map(|candidate| candidate.preset.as_deref().unwrap())
                .collect();
            assert_eq!(candidates, expected, "{label}");
            assert_eq!(resolved.rows()[4].2, source);
        }

        for (card, row_source, model) in [
            (
                CardKeys {
                    model: Some("card-model"),
                    ..CardKeys::default()
                },
                "the card's `model`",
                "card-model",
            ),
            (
                CardKeys {
                    runner: Some("codex"),
                    ..CardKeys::default()
                },
                "the card's `runner`",
                "gpt-test",
            ),
        ] {
            let pinned = settings(&config, card);
            assert_eq!(pinned.candidates.len(), 1);
            assert_eq!(pinned.candidates[0].provider, "codex");
            assert_eq!(pinned.candidates[0].model.as_deref(), Some(model));
            assert_eq!(pinned.rows()[4], ("fallback", None, row_source.to_owned()));
        }
    }

    #[test]
    fn the_candidates_are_the_preset_then_its_fallbacks_in_order() {
        let config = fallback_config();
        let expected = [
            Candidate {
                preset: Some("night".to_owned()),
                provider: "codex".to_owned(),
                model: Some("gpt-test".to_owned()),
                effort: Some("xhigh".to_owned()),
            },
            Candidate {
                preset: Some("deep".to_owned()),
                provider: "claude".to_owned(),
                model: Some("opus".to_owned()),
                effort: Some("low".to_owned()),
            },
            Candidate {
                preset: Some("medium".to_owned()),
                provider: "claude".to_owned(),
                model: Some("sonnet".to_owned()),
                effort: Some("medium".to_owned()),
            },
        ];
        assert_eq!(settings(&config, night_card()).candidates, expected);
        let with_effort = settings(
            &config,
            CardKeys {
                effort: Some("max"),
                ..night_card()
            },
        );
        let overridden = expected.clone().map(|candidate| Candidate {
            effort: Some("max".to_owned()),
            ..candidate
        });
        assert_eq!(with_effort.candidates, overridden);

        let deep_card = CardKeys {
            preset_label: Some("deep"),
            ..CardKeys::default()
        };
        assert_eq!(
            settings(&config, deep_card).candidates,
            [expected[1].clone(), expected[0].clone()]
        );
    }

    #[test]
    fn a_card_that_names_its_model_or_runner_has_no_fallback() {
        let config = fallback_config();
        for (key, model, runner) in [
            ("model", Some("gpt-other"), None),
            ("runner", None, Some("codex")),
            ("model", Some("gpt-other"), Some("codex")),
        ] {
            let pinned = settings(
                &config,
                CardKeys {
                    runner,
                    model,
                    ..night_card()
                },
            );
            assert_eq!(
                pinned.candidates,
                [Candidate {
                    preset: Some("night".to_owned()),
                    provider: "codex".to_owned(),
                    model: Some(model.unwrap_or("gpt-test").to_owned()),
                    effort: Some("xhigh".to_owned()),
                }],
                "{key}"
            );
            assert_eq!(
                pinned.rows()[4],
                ("fallback", None, format!("the card's `{key}`"))
            );
        }
    }

    #[test]
    fn the_first_free_candidate_is_chosen_and_none_free_waits_on_the_first() {
        let settings = settings(&fallback_config(), night_card());
        assert_eq!(
            settings.choose(&|_| true),
            Choice {
                index: 0,
                held: vec![],
            }
        );
        assert_eq!(
            settings.choose(&|c| c.provider != "codex"),
            Choice {
                index: 1,
                held: vec![0],
            }
        );
        assert_eq!(
            settings.choose(&|_| false),
            Choice {
                index: 0,
                held: vec![0, 1, 2],
            }
        );
    }

    #[test]
    fn the_fallback_row_lists_the_candidates() {
        let presets = fallback_config();
        let rows = settings(&presets, night_card()).rows();
        assert_eq!(rows[3].0, "effort");
        assert_eq!(
            rows[4],
            (
                "fallback",
                Some("deep (claude, opus), medium (claude, sonnet)".to_owned()),
                "`identity.test.preset.night.fallback`".to_owned(),
            )
        );
        let without_fallback = settings(&presets, CardKeys::default());
        let without_preset = settings(&config("", "", ""), CardKeys::default());
        for (single, label) in [(without_fallback, Some("medium")), (without_preset, None)] {
            assert_eq!(single.candidates.len(), 1);
            assert_eq!(single.candidates[0].preset.as_deref(), label);
            assert!(single.rows().iter().all(|(key, _, _)| *key != "fallback"));
        }
    }

    #[test]
    fn a_repository_names_the_preset_of_its_unlabelled_cards() {
        let night = "[identity.test.preset.night]\nprovider = 'codex'\n\
                     model = 'gpt-test'\neffort = 'xhigh'\n";
        let config = config(
            &format!("{MEDIUM}{night}"),
            "preset = 'night'\n",
            &format!("[repo.other]\npath = '{ROOT}/other'\nidentity = 'test'\n"),
        );

        let unlabelled = settings(&config, CardKeys::default());
        assert_eq!(unlabelled.preset.unwrap().value, "night");
        assert_eq!(unlabelled.provider.value, "codex");
        assert_eq!(unlabelled.model.value.as_deref(), Some("gpt-test"));
        assert_eq!(unlabelled.effort.value.as_deref(), Some("xhigh"));
        assert_eq!(
            unlabelled.model.source.to_string(),
            "`identity.test.preset.night.model` (`repo.demo.preset`)"
        );

        let labelled = settings(
            &config,
            CardKeys {
                preset_label: Some("medium"),
                ..CardKeys::default()
            },
        );
        let other = resolve(&place(&config, "other"), &CardKeys::default());
        for setting in [labelled, other] {
            assert_eq!(setting.preset.unwrap().value, "medium");
            assert_eq!(setting.provider.value, "claude");
            assert_eq!(setting.model.value.as_deref(), Some("sonnet"));
        }
    }

    #[test]
    fn an_items_caps_are_the_cards_else_the_repositorys_else_the_global_ones() {
        // Each mask indicates the caps set by the card, repository and global budget.
        let layers = [
            (0b000, 0),
            (0b001, 1),
            (0b010, 2),
            (0b011, 2),
            (0b100, 3),
            (0b101, 3),
            (0b110, 3),
            (0b111, 3),
        ];
        let eqv = [
            (None, "the default"),
            (Some(5_000_000), "`[budget] item_eqv`"),
            (Some(8_000_000), "`repo.demo.budget.eqv`"),
            (Some(9_000_000), "the card's `budget.eqv`"),
        ];
        let wall = [
            (None, "the default"),
            (Some(Duration::from_hours(1)), "`[budget] item_wall_clock`"),
            (Some(Duration::from_hours(2)), "`repo.demo.budget.wall`"),
            (Some(Duration::from_hours(3)), "the card's `budget.wall`"),
        ];
        for (eqv_mask, eqv_source) in layers {
            for (wall_mask, wall_source) in layers {
                let repo_budget = match (eqv_mask & 0b010 != 0, wall_mask & 0b010 != 0) {
                    (false, false) => "",
                    (true, false) => "budget = { eqv = '8M' }\n",
                    (false, true) => "budget = { wall = '2h' }\n",
                    (true, true) => "budget = { eqv = '8M', wall = '2h' }\n",
                };
                let global_eqv = if eqv_mask & 0b001 != 0 {
                    EQV
                } else {
                    "[budget]\n"
                };
                let global_wall = if wall_mask & 0b001 != 0 {
                    "item_wall_clock = '1h'\n"
                } else {
                    ""
                };
                let config = config("", repo_budget, &format!("{global_eqv}{global_wall}"));
                let chosen = settings(
                    &config,
                    CardKeys {
                        budget_eqv: (eqv_mask & 0b100 != 0).then_some(9_000_000),
                        budget_wall: (wall_mask & 0b100 != 0).then_some(Duration::from_hours(3)),
                        ..CardKeys::default()
                    },
                );
                assert_eq!(
                    (
                        chosen.budget_eqv.value,
                        chosen.budget_eqv.source.to_string().as_str()
                    ),
                    eqv[eqv_source],
                    "eqv layers {eqv_mask:03b}"
                );
                assert_eq!(
                    (
                        chosen.budget_wall.value,
                        chosen.budget_wall.source.to_string().as_str()
                    ),
                    wall[wall_source],
                    "wall layers {wall_mask:03b}"
                );
            }
        }
    }

    fn cases() -> [Settings; 6] {
        let both = config(
            &format!("{MEDIUM}{HIGH}"),
            REPO_KEYS,
            &format!("{EQV}item_wall_clock = '2h'\n"),
        );
        let only_high = config(HIGH, REPO_KEYS, EQV);
        let no_presets = config("", REPO_KEYS, EQV);
        let plain = CardKeys::default();
        let high = CardKeys {
            preset_label: Some("high"),
            ..plain
        };
        [
            settings(&both, plain),
            settings(&both, high),
            settings(
                &both,
                CardKeys {
                    model: Some("haiku"),
                    effort: Some("max"),
                    verdict_timeout: Some(Duration::from_mins(45)),
                    budget_eqv: Some(9_000_000),
                    budget_wall: Some(Duration::from_hours(3)),
                    ..high
                },
            ),
            settings(&only_high, plain),
            settings(
                &no_presets,
                CardKeys {
                    runner: Some("agy"),
                    effort: Some("high"),
                    ..plain
                },
            ),
            settings(&config("", "", ""), plain),
        ]
    }

    #[test]
    fn each_value_comes_from_the_highest_layer_that_sets_it() {
        let expected: [&[Option<&str>]; 6] = [
            &[
                Some("medium"),
                Some("claude"),
                Some("sonnet"),
                Some("medium"),
                Some("20m"),
                Some("5000000"),
                Some("2h"),
                Some("local"),
            ],
            &[
                Some("high"),
                Some("codex"),
                Some("gpt-test"),
                Some("low"),
                Some("20m"),
                Some("5000000"),
                Some("2h"),
                Some("local"),
            ],
            &[
                Some("high"),
                Some("codex"),
                Some("haiku"),
                Some("max"),
                None,
                Some("45m"),
                Some("9000000"),
                Some("3h"),
                Some("local"),
            ],
            &[
                None,
                Some("claude"),
                Some("opus"),
                Some("low"),
                Some("20m"),
                Some("5000000"),
                None,
                Some("local"),
            ],
            &[
                None,
                Some("agy"),
                Some("opus"),
                Some("high"),
                None,
                Some("20m"),
                Some("5000000"),
                None,
                Some("local"),
            ],
            &[
                None,
                Some("claude"),
                None,
                None,
                Some("30m"),
                None,
                None,
                Some("local"),
            ],
        ];
        for (settings, expected) in cases().into_iter().zip(expected) {
            let rows = settings.rows();
            let values: Vec<_> = rows.iter().map(|(_, value, _)| value.as_deref()).collect();
            assert_eq!(values, expected);
        }
    }

    #[test]
    fn each_value_names_its_source() {
        let expected: [&[&str]; 6] = [
            &[
                "`identity.test.preset.medium` (no preset label)",
                "`identity.test.preset.medium.provider` (no preset label)",
                "`identity.test.preset.medium.model` (no preset label)",
                "`identity.test.preset.medium.effort` (no preset label)",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "`[budget] item_wall_clock`",
                "`repo.demo.landing.mode`",
            ],
            &[
                "`identity.test.preset.high` (the card's label)",
                "`identity.test.preset.high.provider` (the card's label)",
                "`identity.test.preset.high.model` (the card's label)",
                "`repo.demo.effort`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "`[budget] item_wall_clock`",
                "`repo.demo.landing.mode`",
            ],
            &[
                "`identity.test.preset.high` (the card's label)",
                "`identity.test.preset.high.provider` (the card's label)",
                "the card's `model`",
                "the card's `effort`",
                "the card's `model`",
                "the card's `verdict-timeout`",
                "the card's `budget.eqv`",
                "the card's `budget.wall`",
                "`repo.demo.landing.mode`",
            ],
            &[
                "the default",
                "the default",
                "`repo.demo.model`",
                "`repo.demo.effort`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "the default",
                "`repo.demo.landing.mode`",
            ],
            &[
                "the default",
                "the card's `runner`",
                "`repo.demo.model`",
                "the card's `effort`",
                "the card's `runner`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "the default",
                "`repo.demo.landing.mode`",
            ],
            &[
                "the default",
                "the default",
                "the default",
                "the default",
                "`repo.demo.verdict.timeout`",
                "the default",
                "the default",
                "`repo.demo.landing.mode`",
            ],
        ];
        for (settings, expected) in cases().into_iter().zip(expected) {
            let sources: Vec<_> = settings
                .rows()
                .into_iter()
                .map(|(_, _, source)| source)
                .collect();
            assert_eq!(sources, expected);
        }
    }

    #[test]
    fn the_rows_are_in_a_fixed_order_and_render_durations_as_written() {
        let config = config(MEDIUM, "verdict = { timeout = '30m' }\n", EQV);
        let rows = settings(
            &config,
            CardKeys {
                budget_wall: Some(Duration::from_mins(90)),
                ..CardKeys::default()
            },
        )
        .rows();
        let keys: Vec<_> = rows.iter().map(|(key, _, _)| *key).collect();
        assert_eq!(
            keys,
            [
                "preset",
                "provider",
                "model",
                "effort",
                "verdict-timeout",
                "budget.eqv",
                "budget.wall",
                "landing"
            ]
        );
        assert_eq!(rows[4].1.as_deref(), Some("30m"));
        assert_eq!(rows[5].1.as_deref(), Some("5000000"));
        assert_eq!(rows[6].1.as_deref(), Some("1h30m"));
    }
}
