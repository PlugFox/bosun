//! The provider of a claim and its runner (#299, #9, #10).
//!
//! A card's sessions run under one provider, resolved at claim with the
//! [card settings][bosun_config::settings] and kept in the snapshot row's `session_provider`.
//! The claim chooses the first candidate whose account is free. Provider lint refuses the card
//! if its first candidate cannot run here and drops refused fallbacks with a warning.
//! Lint refuses a card whose preset and `runner` name different providers. The refusal names
//! both providers and lists the identity's presets for the card's `runner` ([`refusal`]).
//!
//! [`agent_of`] and [`reader_of`] are the one place that maps a provider to its runner and its
//! program: `claude` to the Claude runner over [`super::Options::agent`], [`CODEX`] to
//! [`CodexRunner`] over [`Runners::codex`] (`codex` as found on `PATH` when the daemon
//! started) with the claim's identity's `codex_home`. The spawn, the resume and the re-attach
//! after a restart all go through them with the claim's provider, so a claim keeps the runner
//! it started with. A provider without a runner refuses its candidate ([`refusal`]).
//!
//! # Codex cards
//!
//! Codex's sandbox is `workspace-write` on the session's working tree, and it cannot write the
//! linked worktree's git directory (#299, "Card 0: probes on Windows"). So a Codex card is
//! refused at lint ([`codex_refusal`]) when its identity has no `codex_home`, when its
//! repository is not in worktree mode (the session would write the user's own checkout), and
//! when its repository's policy lets a session push. Its sessions commit through the `commit`
//! tool ([`super::Options::commit_tool`] holds `codex` in the daemon), and a landing conflict
//! of theirs is Needs you, not a conflict session ([`super::landing`]).
//! The shared build directory is the only extra writable root, and the operator's smoke checks
//! what the sandbox user can do with files the daemon's user creates there during verdict builds.
//! A configured `policy.command_guard` runs in the daemon and typically stops a refused
//! command within about a second of its start. This saves the time of a slow command and tells
//! the resumed session why it stopped. The command can already have taken effect, and its
//! sandbox applies independently of the daemon's check.
//!
//! In #299, the smoke of 2026-12-01 used `codex sandbox -P :workspace` with Codex CLI 0.172.0
//! and the elevated sandbox on Windows 11. The sandbox user could not read the user profile,
//! including the `gh` hosts file, operator token, Codex `auth.json`, `.ssh` and `.gitconfig`.
//! It could not write outside the worktree and could read every tested file outside the profile,
//! including another identity's checkout. Codex has no read deny list. The profile layout
//! protects credentials and databases, and `bosun doctor`'s `codex_reads` check warns about
//! exposed paths (#302). Reading other repositories and using the network are accepted.
//!
//! The account holds (the window limit and the reserve, `crate::control`) are per identity and
//! provider. `Loop::plan_and_claim` skips a card while all its candidates are held.
//! The identity's own `codex_home` supplies its rollouts, including interactive Codex sessions
//! (interactive windows, as for a person's Claude sessions). A Codex card's eqv budget is
//! enforced from its rollout, which the tailer reads within its debounce or at the next
//! rescan (every 45 seconds).
//!
//! # Tests
//!
//! [`Runners::providers`] gives a provider a program the Claude runner runs and reads,
//! and wins over the provider's own runner: the daemon leaves it empty, and the scene harness
//! serves `codex` there with the fake agent, which speaks Claude's stream. Such a runner
//! ([`AgentRunner`]) reports that it does not assign session ids, as Codex's CLI does not: the
//! daemon keeps the id the session reports and resumes by it, while bosun's own id names the
//! session's files (#299). Everything else of a Codex card (its refusals, the `commit` tool,
//! its prompt, its landing) depends on the provider's name and the daemon's options, not on
//! which runner serves it, so the scenes exercise it as the daemon runs it; `CodexRunner`'s
//! own command and stream are `bosun-runner`'s tests, over the captured `codex-stream`
//! fixtures.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bosun_api::LintFinding;
use bosun_config::settings::Settings;
use bosun_queue::{Card, Contract, Lint, Severity};
use bosun_runner::claude::ClaudeRunner;
use bosun_runner::codex::CodexRunner;
use bosun_runner::{
    BackgroundEvent, Denial, Exit, LiveEntry, ProcessExit, Runner, SessionContext, SessionId,
    Spawn, Tail,
};

use super::Options;
use super::session::settings_of;
use crate::control::Control;

pub(crate) use bosun_config::settings::DEFAULT_PROVIDER;

/// The Codex provider (#299): [`CodexRunner`].
pub(crate) const CODEX: &str = "codex";

/// Providers for which the daemon ingests usage from transcripts. This is independent of
/// the ability to read CLI output or look up a limit in a rollout.
const TRANSCRIPT_READERS: &[&str] = &[
    bosun_ingest::claude::PROVIDER,
    bosun_ingest::codex::PROVIDER,
];

pub(crate) fn reads_transcripts(provider: &str) -> bool {
    TRANSCRIPT_READERS.contains(&provider)
}

/// The provider of an attempt whose usage the daemon cannot count. Before its first run,
/// use the provider in the snapshot bound to that attempt.
pub(crate) fn unread_provider(
    runs: &[bosun_store::RunRow],
    attempt: &bosun_store::AttemptRow,
) -> Option<String> {
    runs.iter()
        .find(|run| run.attempt == attempt.attempt.number)
        .map(|run| run.provider.as_str())
        .or(attempt.snapshot_provider.as_deref())
        .filter(|provider| !reads_transcripts(provider))
        .map(str::to_owned)
}

/// The runner of a provider's sessions: the Claude runner, which takes the daemon's session id,
/// for `claude`; [`CodexRunner`] for [`CODEX`]; for a test provider of
/// [`Runners::providers`] the Claude runner reporting that it does not assign
/// ([`Runner::assigns_session_id`]), so the scenes run a provider whose CLI assigns its own id.
#[derive(Debug, Clone)]
pub(crate) struct AgentRunner {
    inner: Inner,
}

#[derive(Debug, Clone)]
enum Inner {
    /// The Claude runner; `assigns`: whether it reports that it takes bosun's id.
    Claude {
        runner: ClaudeRunner,
        assigns: bool,
    },
    Codex(CodexRunner),
}

impl AgentRunner {
    fn runner(&self) -> &dyn Runner {
        match &self.inner {
            Inner::Claude { runner, .. } => runner,
            Inner::Codex(runner) => runner,
        }
    }
}

impl Runner for AgentRunner {
    fn assigns_session_id(&self) -> bool {
        match &self.inner {
            Inner::Claude { assigns, .. } => *assigns,
            Inner::Codex(runner) => runner.assigns_session_id(),
        }
    }

    fn command(&self, ctx: &SessionContext) -> Spawn {
        self.runner().command(ctx)
    }

    fn session_id(&self, line: &str) -> Option<SessionId> {
        self.runner().session_id(line)
    }

    fn live_entries(&self, line: &str) -> Vec<LiveEntry> {
        self.runner().live_entries(line)
    }

    fn commands(&self, line: &str) -> Vec<String> {
        self.runner().commands(line)
    }

    fn wants_command_guard(&self) -> bool {
        match &self.inner {
            Inner::Claude { assigns, .. } => !assigns,
            Inner::Codex(runner) => runner.wants_command_guard(),
        }
    }

    fn background(&self, line: &str) -> Vec<BackgroundEvent> {
        self.runner().background(line)
    }

    fn classify_exit(&self, exit: ProcessExit, tail: &Tail) -> Exit {
        self.runner().classify_exit(exit, tail)
    }

    fn denials(&self, tail: &Tail) -> Vec<Denial> {
        self.runner().denials(tail)
    }

    fn resume_command(&self, id: &SessionId, ctx: &SessionContext) -> Spawn {
        let mut spawn = self.runner().resume_command(id, ctx);
        // Test providers speak Claude's stream and take the same guard note as Codex.
        if matches!(self.inner, Inner::Claude { assigns: false, .. })
            && let (Some(stdin), Some(note)) = (&mut spawn.stdin, &ctx.resume_note)
        {
            stdin.insert_str(0, note);
        }
        spawn
    }
}

/// The Claude runner over `program`, for `provider`.
fn claude_runner(provider: &str, program: &Path) -> AgentRunner {
    AgentRunner {
        inner: Inner::Claude {
            runner: ClaudeRunner::new(program),
            assigns: provider == DEFAULT_PROVIDER,
        },
    }
}

/// The Codex runner over `program`, under `codex_home`.
fn codex_runner(program: &Path, codex_home: &Path) -> AgentRunner {
    AgentRunner {
        inner: Inner::Codex(CodexRunner::new(program, codex_home)),
    }
}

/// Runner availability shared by the loops and the API. Claude always has a runner.
#[derive(Debug, Clone, Default)]
pub(crate) struct Runners {
    /// The Codex CLI as found on `PATH` at boot. Its absence refuses new Codex claims at lint.
    pub(crate) codex: Option<PathBuf>,
    /// Test providers, served by the Claude runner over these programs.
    pub(crate) providers: BTreeMap<String, PathBuf>,
}

/// Whether this daemon has a runner for `provider`: `claude`, [`CODEX`] when its program was
/// found, or a test provider of [`Runners::providers`].
fn has_runner(runners: &Runners, provider: &str) -> bool {
    provider == DEFAULT_PROVIDER
        || runners.providers.contains_key(provider)
        || (provider == CODEX && runners.codex.is_some())
}

/// What a claim's refusal is checked against: its settings context and its identity's
/// ability to supply a Codex home.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) settings: bosun_config::settings::Place<'a>,
    pub(crate) has_codex_home: bool,
}

/// What the loop and API report about a card's next claim.
pub(crate) struct CardLint {
    pub(crate) claimable: bool,
    pub(crate) findings: Vec<LintFinding>,
    pub(crate) settings: Option<Settings>,
    /// The resolved preset declares a fallback, even if the card pins itself to that preset.
    pub(crate) fallback_configured: bool,
}

/// Completes [the static lint][super::static_lint] for the loop, the claim and the API. A
/// refusal of the first candidate refuses the card. A refused fallback is warned about and
/// removed from the resolved settings. Only a card with a parsed contract has settings.
pub(crate) fn card_lint(card: &Card, lint: &Lint, place: Place<'_>, runners: &Runners) -> CardLint {
    let mut claimable = lint.claimable();
    let mut findings = static_findings(lint);
    let settings = lint.contract.as_ref().map(|contract| {
        let mut settings = settings_of(contract, &card.labels, place.settings);
        let mut index = 0;
        settings.candidates.retain(|candidate| {
            let first = index == 0;
            index += 1;
            let Some(reason) = refusal(
                &candidate.provider,
                candidate.preset.as_deref(),
                contract,
                runners,
                place,
            ) else {
                return true;
            };
            if first {
                claimable = false;
                findings.push(LintFinding {
                    severity: "error".to_owned(),
                    message: reason,
                });
            } else {
                let preset = candidate
                    .preset
                    .as_deref()
                    .expect("a fallback names a preset");
                findings.push(LintFinding {
                    severity: "warning".to_owned(),
                    message: format!("the fallback preset `{preset}` cannot run here: {reason}"),
                });
            }
            first
        });
        settings
    });
    let fallback_configured = settings
        .as_ref()
        .and_then(|settings| settings.preset.as_ref())
        .and_then(|preset| place.settings.presets.get(&preset.value))
        .is_some_and(|preset| !preset.fallback.is_empty());
    CardLint {
        claimable,
        findings,
        settings,
        fallback_configured,
    }
}

/// Whether an account is available for a candidate at this point in the plan or claim.
pub(crate) fn is_free(
    control: &Control,
    identity: &str,
    repo: &str,
    provider: &str,
    now: i64,
) -> bool {
    control.hold_of(identity, repo, provider, now).is_none()
}

/// The static findings in check order, with severity and message as separate fields.
pub(crate) fn static_findings(lint: &Lint) -> Vec<LintFinding> {
    lint.findings
        .iter()
        .map(|f| {
            let severity = match f.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            let text = f.to_string();
            let (_, message) = text
                .split_once(": ")
                .expect("a finding starts with its severity");
            LintFinding {
                severity: severity.to_owned(),
                message: message.to_owned(),
            }
        })
        .collect()
}

/// Why a card whose sessions ask for `provider` and `preset` cannot be claimed in `place`: its
/// preset and its `runner` name two providers, a Codex card's own refusal
/// ([`codex_refusal`]), or its provider has no runner. `None`: it can.
fn refusal(
    provider: &str,
    preset: Option<&str>,
    contract: &Contract,
    runners: &Runners,
    place: Place<'_>,
) -> Option<String> {
    if let (Some(preset), Some(runner)) = (preset, &contract.runner)
        && runner != provider
    {
        let theirs: Vec<String> = place
            .settings
            .presets
            .iter()
            .filter(|(_, p)| p.provider == *runner)
            .map(|(name, _)| format!("`{name}`"))
            .collect();
        let labels = if theirs.is_empty() {
            format!(
                "the identity `{}` has no preset of `{runner}`",
                place.settings.identity_name
            )
        } else {
            format!(
                "the identity's presets of `{runner}`, by label: {}",
                theirs.join(", ")
            )
        };
        return Some(format!(
            "the preset `{preset}` runs under the provider `{provider}` and the card's `runner` \
             names `{runner}` ({labels}); label the card with a preset of `{runner}`, drop \
             one, or make them name the same provider"
        ));
    }
    if provider == CODEX
        && let Some(reason) = codex_refusal(preset, contract, place)
    {
        return Some(reason);
    }
    if !has_runner(runners, provider) {
        let why = if provider == CODEX {
            "its program `codex` was not found on PATH when the daemon started".to_owned()
        } else {
            "which has no runner in this daemon".to_owned()
        };
        return Some(format!(
            "the card's sessions run under the provider `{provider}`, {why}"
        ));
    }
    None
}

/// Why a Codex card cannot run in `place` (#299): its identity has no `codex_home`, its
/// repository is not in worktree mode (Codex's `workspace-write` sandbox would write the
/// user's own checkout, and Codex is never spawned there), its repository's policy lets a
/// session push, or it has no preset and no `model` (the repository's `model` is a Claude
/// model). `None`: it can.
fn codex_refusal(preset: Option<&str>, contract: &Contract, place: Place<'_>) -> Option<String> {
    let (repo, identity) = (place.settings.repo_name, place.settings.identity_name);
    if !place.has_codex_home {
        return Some(format!(
            "the card's sessions run under the provider `codex` and the identity \
             `{identity}` has no `codex_home`; set `identity.{identity}.codex_home` to the \
             CODEX_HOME of its Codex account"
        ));
    }
    // Mutant (`mutant_codex_without_worktree`): the worktree check is skipped, and Codex runs
    // in the user's own checkout.
    if place.settings.repo.worktree.is_none()
        && !bosun_mutant::mutant!("mutant_codex_without_worktree")
    {
        return Some(format!(
            "the card's sessions run under the provider `codex` and the repository \
             `{repo}` is not in worktree mode: Codex's sandbox writes its working tree, which \
             would be your own checkout; set `repo.{repo}.worktree`"
        ));
    }
    // Mutant (`mutant_codex_push_allowed`): `push = true` is accepted.
    if place.settings.repo.policy.push && !bosun_mutant::mutant!("mutant_codex_push_allowed") {
        return Some(format!(
            "the card's sessions run under the provider `codex` and the repository \
             `{repo}` sets `push = true`: Codex has no rule that denies a push, so a Codex \
             session never runs where one may push; set `push = false`"
        ));
    }
    if preset.is_none() && contract.model.is_none() {
        return Some(format!(
            "the card's sessions run under the provider `codex` with no preset and no \
             `model`; label the card with a Codex preset of the identity `{identity}`, or set \
             the card's `model`"
        ));
    }
    None
}

/// The runner of `provider`'s sessions, over its program, under `codex_home` (the claim's
/// identity's, for [`CODEX`]). `Err(None)`: the provider's runner exists and its program was
/// not found (`claude` or `codex` not on `PATH`); `Err(Some(reason))`: the provider has no
/// runner, or a Codex claim's identity has no `codex_home`.
pub(crate) fn agent_of(
    options: &Options,
    provider: &str,
    codex_home: Option<&Path>,
) -> Result<AgentRunner, Option<String>> {
    if provider == DEFAULT_PROVIDER {
        let program = options.agent.clone().ok_or(None)?;
        return Ok(claude_runner(provider, &program));
    }
    if let Some(program) = options.runners.providers.get(provider) {
        return Ok(claude_runner(provider, program));
    }
    if provider == CODEX {
        let program = options.runners.codex.clone().ok_or(None)?;
        let home = codex_home.ok_or_else(|| Some(no_codex_home()))?;
        return Ok(codex_runner(&program, home));
    }
    Err(Some(no_runner(provider)))
}

/// The runner that reads `provider`'s sessions' output, whether or not its program is found:
/// a session a previous daemon started is read by the runner it started with. `None`: the
/// provider has no runner, or a Codex claim's identity has no `codex_home` now.
pub(crate) fn reader_of(
    options: &Options,
    provider: &str,
    codex_home: Option<&Path>,
) -> Option<AgentRunner> {
    if provider == DEFAULT_PROVIDER {
        let program = options
            .agent
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_PROVIDER));
        return Some(claude_runner(provider, &program));
    }
    if let Some(program) = options.runners.providers.get(provider) {
        return Some(claude_runner(provider, program));
    }
    if provider == CODEX {
        let program = options
            .runners
            .codex
            .clone()
            .unwrap_or_else(|| PathBuf::from(CODEX));
        return codex_home.map(|home| codex_runner(&program, home));
    }
    None
}

fn no_runner(provider: &str) -> String {
    format!("the provider `{provider}` has no runner in this daemon")
}

fn no_codex_home() -> String {
    "the provider `codex` needs the identity's `codex_home`, and it has none".to_owned()
}
