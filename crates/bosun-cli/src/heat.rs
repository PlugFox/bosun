//! `bosun heat` (#11, part D): heat's proposals of each identity (`heat.list`), active ones by
//! default and every state with `--all`, the sightings too with `--sightings`, and under them
//! each repository's last evaluation and the sightings that wait; `bosun heat evaluate`
//! evaluates now (`heat.evaluate`, #249) and shows what each repository's evaluation did, exiting
//! [`exit::FAILED`] when one failed ([`exit_code`]); `bosun heat dismiss <key>` dismisses one
//! proposal (`heat.dismiss`, with the operator token) and `bosun heat land <key>` records by hand
//! that one's remedy landed (`heat.land`, with the operator token); `bosun heat metrics` the
//! generic metrics the heat detectors test, as the daemon serves them (`heat.metrics`). It
//! prints numbers and draws no conclusions.

use bosun_api::{
    HeatDismissParams, HeatEvaluateParams, HeatEvaluation, HeatLandParams, HeatListParams,
    ReportParams, method,
};
use bosun_client::Client;
use clap::{Args, Subcommand};

use crate::control::connect_operator;
use crate::time::{self, Bound};
use crate::{EXIT_CODES, Failure, Format, Global, Section, exit, markdown};

/// `bosun heat`: without a subcommand, the proposals.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct HeatArgs {
    #[command(subcommand)]
    pub(crate) command: Option<HeatCommand>,
    /// Only this repository's proposals (its name in the configuration); only the identity
    /// that owns it is asked.
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: Option<String>,
    /// Every state, not only the active proposals (open, published, landed).
    #[arg(long)]
    pub(crate) all: bool,
    /// The sightings too: findings one evaluation saw, listed as `sighting`, which wait for a
    /// second evaluation after a finished session.
    #[arg(long)]
    pub(crate) sightings: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum HeatCommand {
    /// The generic metrics per repository, provider and session kind: each says whether it is
    /// exact or an estimate and whether it compares across runners.
    #[command(after_help = EXIT_CODES)]
    Metrics(MetricsArgs),
    /// Evaluates heat now, for each identity (or --identity) or the one that owns --repo, and
    /// prints what each repository's evaluation did and why one failed; exits 1 when one did.
    /// Takes no operator token: it writes only heat's own rows, and an evaluation without a
    /// newly finished session promotes, forgets and counts nothing again.
    #[command(after_help = EXIT_CODES)]
    Evaluate(EvaluateArgs),
    /// Dismisses an open or published proposal of one identity (--identity) by its key: its
    /// subject is not proposed again for 90 days. Sends the operator token.
    #[command(after_help = EXIT_CODES)]
    Dismiss(DismissArgs),
    /// Records that the remedy of an open or published proposal of one identity (--identity)
    /// landed now, optionally as a commit (--sha): its follow-up is due one window later.
    /// Sends the operator token.
    #[command(after_help = EXIT_CODES)]
    Land(LandArgs),
}

impl HeatArgs {
    /// The repository the command is limited to, which picks the identity that owns it.
    pub(crate) fn repo(&self) -> Option<&str> {
        match &self.command {
            Some(HeatCommand::Metrics(args)) => args.repo.as_deref(),
            Some(HeatCommand::Evaluate(args)) => args.repo.as_deref(),
            Some(HeatCommand::Dismiss(_) | HeatCommand::Land(_)) => None,
            None => self.repo.as_deref(),
        }
    }

    /// The range `[since, until)` of `heat metrics`; `None` for the others, which take none.
    pub(crate) fn range(&self, now_ms: i64) -> Option<(i64, i64)> {
        match &self.command {
            Some(HeatCommand::Metrics(args)) => Some(args.range(now_ms)),
            _ => None,
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct MetricsArgs {
    /// Messages at or after this time [default: 14 days before --until]. The same forms as
    /// tokens --since.
    #[arg(long, value_name = "TIME", value_parser = time::parse_bound)]
    pub(crate) since: Option<Bound>,
    /// Messages before this time [default: now].
    #[arg(long, value_name = "TIME", value_parser = time::parse_bound)]
    pub(crate) until: Option<Bound>,
    /// Only this repository (its name in the configuration).
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct EvaluateArgs {
    /// Only this repository (its name in the configuration); only the identity that owns it
    /// is asked.
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct LandArgs {
    /// The proposal's key, the first column of `bosun heat`.
    #[arg(value_name = "KEY")]
    pub(crate) key: String,
    /// The commit that landed the remedy, 7 to 40 hex digits.
    #[arg(long, value_name = "SHA")]
    pub(crate) sha: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct DismissArgs {
    /// The proposal's key, the first column of `bosun heat`.
    #[arg(value_name = "KEY")]
    pub(crate) key: String,
    /// Why it is dismissed.
    #[arg(long, value_name = "TEXT")]
    pub(crate) reason: Option<String>,
}

/// The default length of the range of `heat metrics`.
const FORTNIGHT_MS: i64 = 14 * 24 * 3_600_000;

impl MetricsArgs {
    /// The range `[since, until)`: `until` defaults to now, `since` to 14 days before `until`.
    fn range(&self, now_ms: i64) -> (i64, i64) {
        let until = self.until.map_or(now_ms, |b| b.resolve(now_ms));
        let since = self
            .since
            .map_or_else(|| until.saturating_sub(FORTNIGHT_MS), |b| b.resolve(now_ms));
        (since, until)
    }
}

/// The exit code of `heat evaluate` for one identity's `evaluation`: [`exit::FAILED`] when a
/// repository's evaluation failed, else 0.
pub(crate) fn exit_code(evaluation: &HeatEvaluation) -> u8 {
    // Mutant (`mutant_cli_heat_evaluate_error_exits_zero`): a failed repository exits 0.
    if bosun_mutant::mutant!("mutant_cli_heat_evaluate_error_exits_zero") {
        return 0;
    }
    if evaluation.repos.iter().any(|r| r.error.is_some()) {
        exit::FAILED
    } else {
        0
    }
}

/// One identity's section of `heat`, `heat evaluate` or `heat metrics`, with its exit code
/// (nonzero only for a failed evaluation).
async fn section(
    client: &mut Client,
    identity: &str,
    args: &HeatArgs,
    now_ms: i64,
) -> Result<(Section, u8), Failure> {
    match &args.command {
        Some(HeatCommand::Evaluate(evaluate)) => {
            let ask = HeatEvaluateParams {
                identity: identity.to_owned(),
                repo: evaluate.repo.clone(),
            };
            let evaluation = client.call::<method::HeatEvaluate>(&ask).await?;
            let code = exit_code(&evaluation);
            let section = Section::of(
                &evaluation.identity.clone(),
                &evaluation,
                markdown::heat::heat_evaluation,
            )?;
            Ok((section, code))
        }
        Some(HeatCommand::Metrics(metrics)) => {
            let (from_ms, to_ms) = metrics.range(now_ms);
            let ask = ReportParams {
                identity: identity.to_owned(),
                from_ms,
                to_ms,
                repo: metrics.repo.clone(),
            };
            let metrics = client.call::<method::HeatMetrics>(&ask).await?;
            let section = Section::of(
                &metrics.identity.clone(),
                &metrics,
                markdown::heat::heat_metrics,
            )?;
            Ok((section, 0))
        }
        None => {
            let ask = HeatListParams {
                identity: identity.to_owned(),
                repo: args.repo.clone(),
                all: args.all,
                sightings: args.sightings,
            };
            let proposals = client.call::<method::HeatList>(&ask).await?;
            let sightings = args.sightings;
            let section = Section::of(&proposals.identity.clone(), &proposals, |list, out| {
                markdown::heat::heat_proposals(list, sightings, out);
            })?;
            Ok((section, 0))
        }
        // Answered by `dismiss`, before any identity is resolved.
        Some(HeatCommand::Dismiss(_)) => Err(Failure::new(
            exit::FAILED,
            "heat dismiss names one identity",
        )),
        // Answered by `land`, likewise.
        Some(HeatCommand::Land(_)) => {
            Err(Failure::new(exit::FAILED, "heat land names one identity"))
        }
    }
}

/// The sections of `heat`, `heat evaluate` or `heat metrics` for the identities `names`, and the
/// failure to exit with when an evaluation failed (its stdout is the caller's to set).
pub(crate) async fn sections(
    client: &mut Client,
    names: &[String],
    args: &HeatArgs,
    now_ms: i64,
) -> Result<(Vec<Section>, Option<Failure>), Failure> {
    let mut sections = Vec::new();
    let mut code = 0;
    for name in names {
        let (section, exit) = section(client, name, args, now_ms).await?;
        sections.push(section);
        code = code.max(exit);
    }
    let failure =
        (code != 0).then(|| Failure::new(code, "heat: the evaluation of a repository failed"));
    Ok((sections, failure))
}

/// `heat dismiss`: one identity, named by `--identity`, and the operator token.
pub(crate) async fn dismiss(global: &Global, args: &DismissArgs) -> Result<String, Failure> {
    let identity = global.identity.clone().ok_or_else(|| {
        Failure::new(
            exit::USAGE,
            "heat dismiss changes one identity's proposal: pass --identity",
        )
    })?;
    let (mut client, operator) = connect_operator(global).await?;
    let dismissed = client
        .call::<method::HeatDismiss>(&HeatDismissParams {
            operator,
            identity: identity.clone(),
            key: args.key.clone(),
            reason: args.reason.clone(),
        })
        .await?;
    Ok(match global.format {
        Format::Json => {
            let mut text = serde_json::to_string_pretty(&dismissed).unwrap_or_default();
            text.push('\n');
            text
        }
        _ => format!(
            "{identity}: proposal {} ({} on {}) dismissed\n",
            dismissed.key, dismissed.detector, dismissed.subject
        ),
    })
}

/// `heat land`: one identity, named by `--identity`, and the operator token.
pub(crate) async fn land(global: &Global, args: &LandArgs) -> Result<String, Failure> {
    let identity = global.identity.clone().ok_or_else(|| {
        Failure::new(
            exit::USAGE,
            "heat land changes one identity's proposal: pass --identity",
        )
    })?;
    let (mut client, operator) = connect_operator(global).await?;
    let landed = client
        .call::<method::HeatLand>(&HeatLandParams {
            operator,
            identity: identity.clone(),
            key: args.key.clone(),
            sha: args.sha.clone(),
        })
        .await?;
    Ok(match global.format {
        Format::Json => {
            let mut text = serde_json::to_string_pretty(&landed).unwrap_or_default();
            text.push('\n');
            text
        }
        _ => format!(
            "{identity}: proposal {} ({} on {}) landed at {}\n",
            landed.key,
            landed.detector,
            landed.subject,
            landed.landed_sha.as_deref().unwrap_or("no commit")
        ),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use clap::Parser as _;

    use bosun_api::{HeatEvaluation, HeatRepoEvaluation, RepoRef};

    use super::{HeatCommand, exit_code};
    use crate::{Cli, Command, exit};

    /// One repository's evaluation of `name`, failed with `error` when it is set.
    pub(crate) fn repo_evaluation(name: &str, error: Option<&str>) -> HeatRepoEvaluation {
        HeatRepoEvaluation {
            repo: RepoRef {
                name: Some(name.to_owned()),
                path: format!("/fixture/{name}"),
            },
            findings: 4,
            sightings: 2,
            promoted: 1,
            held_back: 3,
            waiting: 5,
            fresh: true,
            seen: 6,
            forgotten: 7,
            expired: 8,
            cooled_down: 0,
            skipped: 0,
            landed: 9,
            measured: 10,
            insufficient: Vec::new(),
            error: error.map(str::to_owned),
        }
    }

    /// #249: `heat evaluate` takes `--repo`, which picks the identity that owns it, and no
    /// range; `heat --sightings` lists the sightings.
    #[test]
    fn heat_evaluate_takes_a_repository() {
        let cli = Cli::try_parse_from(["bosun", "heat", "evaluate", "--repo", "alpha"]).unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        let Some(HeatCommand::Evaluate(evaluate)) = &args.command else {
            panic!("{args:?}");
        };
        assert_eq!(evaluate.repo.as_deref(), Some("alpha"));
        assert_eq!(args.repo(), Some("alpha"));
        assert_eq!(args.range(0), None);

        let cli = Cli::try_parse_from(["bosun", "heat", "evaluate", "--identity", "work"]).unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert!(matches!(args.command, Some(HeatCommand::Evaluate(_))));
        assert_eq!(args.repo(), None);
        assert_eq!(cli.global.identity.as_deref(), Some("work"));

        let cli = Cli::try_parse_from(["bosun", "heat", "--sightings"]).unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert!(args.sightings && args.command.is_none(), "{args:?}");
    }

    /// #249: an evaluation exits 0 when every repository's succeeded and `exit::FAILED` when
    /// one failed (`mutant_cli_heat_evaluate_error_exits_zero` exits 0 either way).
    #[test]
    fn an_evaluation_with_a_failed_repository_exits_nonzero() {
        let mut evaluation = HeatEvaluation {
            identity: "work".to_owned(),
            at_ms: 0,
            repos: vec![
                repo_evaluation("alpha", None),
                repo_evaluation("beta", None),
            ],
        };
        assert_eq!(exit_code(&evaluation), 0);
        evaluation.repos[1].error = Some("the store is busy".to_owned());
        assert_eq!(exit_code(&evaluation), exit::FAILED);
        evaluation.repos.clear();
        assert_eq!(exit_code(&evaluation), 0);
    }

    #[test]
    fn the_range_of_heat_metrics_is_fourteen_days_before_now_by_default() {
        let cli = Cli::try_parse_from(["bosun", "heat", "metrics", "--repo", "alpha"]).unwrap();
        let Command::Heat(command) = &cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(command.repo(), Some("alpha"));
        let now = 2_000_000_000_000;
        assert_eq!(command.range(now), Some((now - 14 * 86_400_000, now)));
    }

    #[test]
    fn heat_without_a_subcommand_lists_and_dismiss_takes_a_key() {
        let cli = Cli::try_parse_from(["bosun", "heat", "--repo", "beta", "--all"]).unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert!(args.command.is_none() && args.all, "{args:?}");
        assert_eq!(args.repo(), Some("beta"));
        assert_eq!(args.range(0), None);

        let cli = Cli::try_parse_from([
            "bosun",
            "heat",
            "dismiss",
            "0123456789abcdef",
            "--identity",
            "work",
            "--reason",
            "not worth it",
        ])
        .unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        let Some(HeatCommand::Dismiss(dismiss)) = &args.command else {
            panic!("{args:?}");
        };
        assert_eq!(dismiss.key, "0123456789abcdef");
        assert_eq!(dismiss.reason.as_deref(), Some("not worth it"));
        assert_eq!(cli.global.identity.as_deref(), Some("work"));

        let cli = Cli::try_parse_from([
            "bosun",
            "heat",
            "land",
            "0123456789abcdef",
            "--identity",
            "work",
            "--sha",
            "0123abc",
        ])
        .unwrap();
        let Command::Heat(args) = &cli.command else {
            panic!("{cli:?}");
        };
        let Some(HeatCommand::Land(land)) = &args.command else {
            panic!("{args:?}");
        };
        assert_eq!(land.key, "0123456789abcdef");
        assert_eq!(land.sha.as_deref(), Some("0123abc"));
        assert_eq!(args.repo(), None);
        assert_eq!(cli.global.identity.as_deref(), Some("work"));
    }
}
