//! Effective settings of a card, with the source of each value.
//!
//! | Setting | Precedence, highest first |
//! | --- | --- |
//! | `preset` | The card's preset label, then `repo.<name>.preset`, then `medium` if defined, then none. |
//! | `provider` | The selected preset's `provider`, then the card's `runner`, then `claude`. |
//! | `model` | The card's `model`, then the selected preset's `model` (or `repo.<name>.model` when no preset applies), then none. |
//! | `effort` | The card's `effort`, then the selected preset's `effort`, then `repo.<name>.effort`, then none. |
//! | `verdict-timeout` | The card's `verdict-timeout`, then `repo.<name>.verdict.timeout` (including its parsed default). |
//! | `budget.eqv` | The card's `budget.eqv`, then `repo.<name>.budget.eqv`, then `[budget] item_eqv`, then none. |
//! | `budget.wall` | The card's `budget.wall`, then `repo.<name>.budget.wall`, then `[budget] item_wall_clock`, then none. |
//! | `landing` | `repo.<name>.landing.mode` (including its parsed default). |

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::time::Duration;

use crate::{Budget, LandingMode, Preset, Repo, read::DURATION_UNITS};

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
    pub budget: &'a Budget,
}

/// How a preset was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Label,
    Repo(String),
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
                    Picked::Fallback => f.write_str("` (no preset label)"),
                }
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
    pub verdict_timeout: Setting<Duration>,
    pub budget_eqv: Setting<Option<u64>>,
    pub budget_wall: Setting<Option<Duration>>,
    pub landing: Setting<LandingMode>,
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
            // Mutant (`mutant_loop_preset_no_medium`): the `medium` fallback is skipped.
            if bosun_mutant::mutant!("mutant_loop_preset_no_medium") {
                return None;
            }
            place
                .presets
                .get_key_value("medium")
                .map(|(label, preset)| (label.as_str(), preset, Picked::Fallback))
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
    let (preset, provider, model, effort) =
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
            )
        };

    // Mutant (`mutant_settings_card_timeout_ignored`): the repository's timeout wins.
    let card_timeout = card
        .verdict_timeout
        .filter(|_| !bosun_mutant::mutant!("mutant_settings_card_timeout_ignored"));
    let verdict_timeout = card_timeout.map_or_else(
        || Setting::new(place.repo.verdict.timeout, repo_source("verdict.timeout")),
        |value| {
            Setting::new(
                value,
                Source::Card {
                    key: "verdict-timeout",
                },
            )
        },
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
    /// The settings in display order, as a key, an optional value and a source.
    #[must_use]
    pub fn rows(&self) -> Vec<(&'static str, Option<String>, String)> {
        let preset = self.preset.as_ref().map_or_else(
            || ("preset", None, Source::Default.to_string()),
            |setting| setting.row("preset", |value| Some(value.clone())),
        );
        vec![
            preset,
            self.provider.row("provider", |value| Some(value.clone())),
            self.model.row("model", Clone::clone),
            self.effort.row("effort", Clone::clone),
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
        ]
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
            budget: &config.budget,
        }
    }

    fn settings(config: &Config, card: CardKeys<'_>) -> Settings {
        resolve(&place(config, "demo"), &card)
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
        let expected = [
            [
                Some("medium"),
                Some("claude"),
                Some("sonnet"),
                Some("medium"),
                Some("20m"),
                Some("5000000"),
                Some("2h"),
                Some("local"),
            ],
            [
                Some("high"),
                Some("codex"),
                Some("gpt-test"),
                Some("low"),
                Some("20m"),
                Some("5000000"),
                Some("2h"),
                Some("local"),
            ],
            [
                Some("high"),
                Some("codex"),
                Some("haiku"),
                Some("max"),
                Some("45m"),
                Some("9000000"),
                Some("3h"),
                Some("local"),
            ],
            [
                None,
                Some("claude"),
                Some("opus"),
                Some("low"),
                Some("20m"),
                Some("5000000"),
                None,
                Some("local"),
            ],
            [
                None,
                Some("agy"),
                Some("opus"),
                Some("high"),
                Some("20m"),
                Some("5000000"),
                None,
                Some("local"),
            ],
            [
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
            let values: Vec<_> = settings
                .rows()
                .into_iter()
                .map(|(_, value, _)| value)
                .collect();
            assert_eq!(values, expected.map(|value| value.map(str::to_owned)));
        }
    }

    #[test]
    fn each_value_names_its_source() {
        let expected = [
            [
                "`identity.test.preset.medium` (no preset label)",
                "`identity.test.preset.medium.provider` (no preset label)",
                "`identity.test.preset.medium.model` (no preset label)",
                "`identity.test.preset.medium.effort` (no preset label)",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "`[budget] item_wall_clock`",
                "`repo.demo.landing.mode`",
            ],
            [
                "`identity.test.preset.high` (the card's label)",
                "`identity.test.preset.high.provider` (the card's label)",
                "`identity.test.preset.high.model` (the card's label)",
                "`repo.demo.effort`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "`[budget] item_wall_clock`",
                "`repo.demo.landing.mode`",
            ],
            [
                "`identity.test.preset.high` (the card's label)",
                "`identity.test.preset.high.provider` (the card's label)",
                "the card's `model`",
                "the card's `effort`",
                "the card's `verdict-timeout`",
                "the card's `budget.eqv`",
                "the card's `budget.wall`",
                "`repo.demo.landing.mode`",
            ],
            [
                "the default",
                "the default",
                "`repo.demo.model`",
                "`repo.demo.effort`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "the default",
                "`repo.demo.landing.mode`",
            ],
            [
                "the default",
                "the card's `runner`",
                "`repo.demo.model`",
                "the card's `effort`",
                "`repo.demo.verdict.timeout`",
                "`[budget] item_eqv`",
                "the default",
                "`repo.demo.landing.mode`",
            ],
            [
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
