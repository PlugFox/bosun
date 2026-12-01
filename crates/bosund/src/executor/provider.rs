//! The provider of a claim and its runner (#299, #9, #10).
//!
//! A card's sessions run under one provider, resolved once before its claim ([`of_card`]) and
//! kept with what its sessions ask for ([`super::session::Asked::provider`], stored in the
//! snapshot row's `session_provider`): the provider of the card's preset, else the card's
//! `runner`, else [`DEFAULT_PROVIDER`]. A card whose preset and `runner` name two different
//! providers is refused at lint, naming both and the identity's presets of the card's
//! `runner` ([`refusal`]): a card that names `runner = "codex"` and no preset label gets the
//! fallback preset `medium`, a Claude one, so it is refused with the labels that would run it,
//! never run under Claude.
//!
//! [`agent_of`] and [`reader_of`] are the one place that maps a provider to its runner and its
//! program: `claude` to the Claude runner over [`super::Options::agent`], [`CODEX`] to
//! [`CodexRunner`] over [`super::Options::codex`] (`codex` as found on `PATH` when the daemon
//! started) with the claim's identity's `codex_home`. The spawn, the resume and the re-attach
//! after a restart all go through them with the claim's provider, so a claim keeps the runner
//! it started with. A provider without a runner refuses its card where a lint refusal goes,
//! never spawned ([`refusal`]); a program that was not found is the agent CLI's own fast death
//! at spawn, as a missing `claude` is.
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
//!
//! What a Codex session cannot be kept from: Codex's sandbox on Windows has no read deny list.
//! Claude's settings deny a session the operator token file and the identity's
//! `gh_config_dir`; a Codex session can read whatever the sandbox's user can read. The real
//! Windows smoke checks whether that user (another Windows account) can read the identity's
//! `gh_config_dir`; nothing here enforces it.
//!
//! The account holds (the window limit and the reserve, `crate::control`) are per identity and
//! provider: a held provider holds only its own cards (`Loop::plan_and_claim` skips them).
//!
//! # Tests
//!
//! [`super::Options::providers`] gives a provider a program the Claude runner runs and reads,
//! and wins over the provider's own runner: the daemon leaves it empty, and the scene harness
//! serves `codex` there with the fake agent, which speaks Claude's stream. Such a runner
//! ([`AgentRunner`]) reports that it does not assign session ids, as Codex's CLI does not: the
//! daemon keeps the id the session reports and resumes by it, while bosun's own id names the
//! session's files (#299). Everything else of a Codex card (its refusals, the `commit` tool,
//! its prompt, its landing) depends on the provider's name and the daemon's options, not on
//! which runner serves it, so the scenes exercise it as the daemon runs it; `CodexRunner`'s
//! own command and stream are `bosun-runner`'s tests, over the captured `codex-stream`
//! fixtures.

use std::path::{Path, PathBuf};

use bosun_runner::claude::ClaudeRunner;
use bosun_runner::codex::CodexRunner;
use bosun_runner::{
    BackgroundEvent, Denial, Exit, LiveEntry, ProcessExit, Runner, SessionContext, SessionId,
    Spawn, Tail,
};

use super::Options;
use super::session::Asked;

/// The provider of a card with no preset and no `runner`, and of a claim stored before the
/// provider was (#299): the Claude runner's sessions in the store.
pub(crate) const DEFAULT_PROVIDER: &str = "claude";

/// The Codex provider (#299): [`CodexRunner`].
pub(crate) const CODEX: &str = "codex";

/// Providers for which the daemon ingests usage from transcripts. This is independent of
/// the ability to read CLI output or look up a limit in a rollout.
const TRANSCRIPT_READERS: &[&str] = &[bosun_ingest::claude::PROVIDER];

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
/// [`super::Options::providers`] the Claude runner reporting that it does not assign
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
        self.runner().resume_command(id, ctx)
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

/// The provider of a card's sessions: its preset's provider (`preset`), else its `runner`,
/// else [`DEFAULT_PROVIDER`]. When the preset and the `runner` differ, [`refusal`] refuses the
/// card; the preset's is returned meanwhile.
pub(crate) fn of_card(preset: Option<&bosun_config::Preset>, runner: Option<&str>) -> String {
    preset
        .map(|p| p.provider.as_str())
        .or(runner)
        .unwrap_or(DEFAULT_PROVIDER)
        .to_owned()
}

/// Whether this daemon has a runner for `provider`: `claude`, [`CODEX`] when its program was
/// found, or a test provider of [`super::Options::providers`].
pub(crate) fn has_runner(options: &Options, provider: &str) -> bool {
    provider == DEFAULT_PROVIDER
        || options.providers.contains_key(provider)
        || (provider == CODEX && options.codex.is_some())
}

/// What a claim's refusal is checked against: the repository and its identity, by name, and
/// the identity's presets.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) repo_name: &'a str,
    pub(crate) repo: &'a bosun_config::Repo,
    pub(crate) identity_name: &'a str,
    pub(crate) identity: &'a bosun_config::Identity,
}

/// Why a card whose sessions ask for `asked` cannot be claimed in `place`, as a lint error: its
/// preset and its `runner` name two providers, a Codex card's own refusal
/// ([`codex_refusal`]), or its provider has no runner. `None`: it can.
pub(crate) fn refusal(
    asked: &Asked,
    contract: &bosun_queue::Contract,
    options: &Options,
    place: Place<'_>,
) -> Option<String> {
    if let (Some(preset), Some(runner)) = (&asked.preset, &contract.runner)
        && *runner != asked.provider
    {
        let theirs: Vec<String> = place
            .identity
            .presets
            .iter()
            .filter(|(_, p)| p.provider == *runner)
            .map(|(name, _)| format!("`{name}`"))
            .collect();
        let labels = if theirs.is_empty() {
            format!(
                "the identity `{}` has no preset of `{runner}`",
                place.identity_name
            )
        } else {
            format!(
                "the identity's presets of `{runner}`, by label: {}",
                theirs.join(", ")
            )
        };
        return Some(format!(
            "error: the preset `{preset}` runs under the provider `{}` and the card's `runner` \
             names `{runner}` ({labels}); label the card with a preset of `{runner}`, drop \
             one, or make them name the same provider",
            asked.provider
        ));
    }
    if asked.provider == CODEX
        && let Some(reason) = codex_refusal(asked, contract, place)
    {
        return Some(reason);
    }
    if !has_runner(options, &asked.provider) {
        let why = if asked.provider == CODEX {
            "its program `codex` was not found on PATH when the daemon started".to_owned()
        } else {
            "which has no runner in this daemon".to_owned()
        };
        return Some(format!(
            "error: the card's sessions run under the provider `{}`, {why}",
            asked.provider
        ));
    }
    None
}

/// Why a Codex card cannot run in `place` (#299): its identity has no `codex_home`, its
/// repository is not in worktree mode (Codex's `workspace-write` sandbox would write the
/// user's own checkout, and Codex is never spawned there), its repository's policy lets a
/// session push, or it has no preset and no `model` (the repository's `model` is a Claude
/// model). `None`: it can.
pub(crate) fn codex_refusal(
    asked: &Asked,
    contract: &bosun_queue::Contract,
    place: Place<'_>,
) -> Option<String> {
    let (repo, identity) = (place.repo_name, place.identity_name);
    if place.identity.codex_home.is_none() {
        return Some(format!(
            "error: the card's sessions run under the provider `codex` and the identity \
             `{identity}` has no `codex_home`; set `identity.{identity}.codex_home` to the \
             CODEX_HOME of its Codex account"
        ));
    }
    // Mutant (`mutant_codex_without_worktree`): the worktree check is skipped, and Codex runs
    // in the user's own checkout.
    if place.repo.worktree.is_none() && !bosun_mutant::mutant!("mutant_codex_without_worktree") {
        return Some(format!(
            "error: the card's sessions run under the provider `codex` and the repository \
             `{repo}` is not in worktree mode: Codex's sandbox writes its working tree, which \
             would be your own checkout; set `repo.{repo}.worktree`"
        ));
    }
    // Mutant (`mutant_codex_push_allowed`): `push = true` is accepted.
    if place.repo.policy.push && !bosun_mutant::mutant!("mutant_codex_push_allowed") {
        return Some(format!(
            "error: the card's sessions run under the provider `codex` and the repository \
             `{repo}` sets `push = true`: Codex has no rule that denies a push, so a Codex \
             session never runs where one may push; set `push = false`"
        ));
    }
    if asked.preset.is_none() && contract.model.is_none() {
        return Some(format!(
            "error: the card's sessions run under the provider `codex` with no preset and no \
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
    if let Some(program) = options.providers.get(provider) {
        return Ok(claude_runner(provider, program));
    }
    if provider == CODEX {
        let program = options.codex.clone().ok_or(None)?;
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
    if let Some(program) = options.providers.get(provider) {
        return Some(claude_runner(provider, program));
    }
    if provider == CODEX {
        let program = options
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
