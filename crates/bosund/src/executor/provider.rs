//! The provider of a claim and its runner (#299, #9, #10).
//!
//! A card's sessions run under one provider, resolved once before its claim ([`of_card`]) and
//! kept with what its sessions ask for ([`super::session::Asked::provider`], stored in the
//! snapshot row's `session_provider`): the provider of the card's preset, else the card's
//! `runner`, else [`DEFAULT_PROVIDER`]. A card whose preset and `runner` name two different
//! providers is refused at lint, naming both ([`refusal`]).
//!
//! [`agent_of`] and [`reader_of`] are the one place that maps a provider to its runner and its
//! program: `claude` to the Claude runner and [`super::Options::agent`]. The spawn, the resume
//! and the re-attach after a restart all go through them with the claim's provider, so a claim
//! keeps the runner it started with. A provider without a runner refuses its card where a lint
//! refusal goes, never spawned ([`refusal`]).
//!
//! The account holds (the window limit and the reserve, `crate::control`) are per identity and
//! provider: a held provider holds only its own cards (`Loop::plan_and_claim` skips them).
//!
//! Tests: [`super::Options::providers`] gives other providers a program the Claude runner
//! runs and reads. The daemon leaves it empty; the scene harness serves a second provider
//! (`codex`) with the fake agent there, which is the least intrusive way to run a second
//! provider before its runner exists. Such a provider's runner ([`AgentRunner`]) reports that
//! it does not assign session ids, as Codex's CLI does not: the daemon keeps the id the session
//! reports and resumes by it, while bosun's own id names the session's files (#299).

use std::collections::BTreeMap;
use std::path::PathBuf;

use bosun_runner::claude::ClaudeRunner;
use bosun_runner::{
    BackgroundEvent, Denial, Exit, LiveEntry, ProcessExit, Runner, SessionContext, SessionId,
    Spawn, Tail,
};

/// The runner of a provider's sessions: the Claude runner, which takes the daemon's session id
/// for `claude`; for a test provider of [`super::Options::providers`] the same runner reporting
/// that it does not ([`Runner::assigns_session_id`]), so the scenes run a provider whose CLI
/// assigns its own id.
#[derive(Debug, Clone)]
pub(crate) struct AgentRunner {
    inner: ClaudeRunner,
    assigns: bool,
}

impl Runner for AgentRunner {
    fn assigns_session_id(&self) -> bool {
        self.assigns
    }

    fn command(&self, ctx: &SessionContext) -> Spawn {
        self.inner.command(ctx)
    }

    fn session_id(&self, line: &str) -> Option<SessionId> {
        self.inner.session_id(line)
    }

    fn live_entries(&self, line: &str) -> Vec<LiveEntry> {
        self.inner.live_entries(line)
    }

    fn background(&self, line: &str) -> Vec<BackgroundEvent> {
        self.inner.background(line)
    }

    fn classify_exit(&self, exit: ProcessExit, tail: &Tail) -> Exit {
        self.inner.classify_exit(exit, tail)
    }

    fn denials(&self, tail: &Tail) -> Vec<Denial> {
        self.inner.denials(tail)
    }

    fn resume_command(&self, id: &SessionId, ctx: &SessionContext) -> Spawn {
        self.inner.resume_command(id, ctx)
    }
}

fn runner_of(provider: &str, program: &std::path::Path) -> AgentRunner {
    AgentRunner {
        inner: ClaudeRunner::new(program),
        assigns: provider == DEFAULT_PROVIDER,
    }
}

use super::Options;
use super::session::Asked;

/// The provider of a card with no preset and no `runner`, and of a claim stored before the
/// provider was (#299): the Claude runner's sessions in the store.
pub(crate) const DEFAULT_PROVIDER: &str = "claude";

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

/// Whether this daemon has a runner for `provider`.
pub(crate) fn has_runner(options: &Options, provider: &str) -> bool {
    provider == DEFAULT_PROVIDER || options.providers.contains_key(provider)
}

/// Why a card whose sessions ask for `asked` cannot be claimed here, as a lint error: its
/// preset and its `runner` name two providers, or its provider has no runner. `None`: it can.
pub(crate) fn refusal(
    asked: &Asked,
    contract: &bosun_queue::Contract,
    options: &Options,
) -> Option<String> {
    if let (Some(preset), Some(runner)) = (&asked.preset, &contract.runner)
        && *runner != asked.provider
    {
        return Some(format!(
            "error: the preset `{preset}` runs under the provider `{}` and the card's `runner` \
             names `{runner}`; drop one, or make them name the same provider",
            asked.provider
        ));
    }
    if !has_runner(options, &asked.provider) {
        return Some(format!(
            "error: the card's sessions run under the provider `{}`, which has no runner in \
             this daemon",
            asked.provider
        ));
    }
    None
}

/// The runner of `provider`'s sessions, over its program. `Err(None)`: the provider's runner
/// exists and its program was not found (`claude` not on `PATH`); `Err(Some(reason))`: the
/// provider has no runner.
pub(crate) fn agent_of(options: &Options, provider: &str) -> Result<AgentRunner, Option<String>> {
    let program = if provider == DEFAULT_PROVIDER {
        options.agent.clone().ok_or(None)?
    } else {
        program_of(&options.providers, provider)?
    };
    Ok(runner_of(provider, &program))
}

/// The runner that reads `provider`'s sessions' output, whether or not its program is found:
/// a session a previous daemon started is read by the runner it started with. `None`: the
/// provider has no runner.
pub(crate) fn reader_of(options: &Options, provider: &str) -> Option<AgentRunner> {
    if provider == DEFAULT_PROVIDER {
        let program = options
            .agent
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_PROVIDER));
        return Some(runner_of(provider, &program));
    }
    options
        .providers
        .get(provider)
        .map(|program| runner_of(provider, program))
}

fn program_of(
    providers: &BTreeMap<String, PathBuf>,
    provider: &str,
) -> Result<PathBuf, Option<String>> {
    providers.get(provider).cloned().ok_or_else(|| {
        Some(format!(
            "the provider `{provider}` has no runner in this daemon"
        ))
    })
}
