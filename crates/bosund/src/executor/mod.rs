//! The loop of one repository (#7, #62): claim the next Ready card, run it to Done or Needs you,
//! and go on to the next, one item at a time, in the repository's main checkout.
//!
//! # The executor
//!
//! [`bosun_core::step`] decides; this module performs. Every arrow is written to the store
//! ([`Write::Transition`]) before any of its effects is performed, so an effect never happens
//! without its row (#1, invariant 7); every effect carries the key the machine gave it. The
//! effects:
//!
//! | Effect | Performed by |
//! | --- | --- |
//! | `Claim` | the claim task ([`claim`]): claim write and re-read (#5), snapshot, static lint, base capture, the verdict on the base commit (D7), the configuration and policy hashes |
//! | `Spawn` | the session task ([`session`]): fail-closed identity checks, the prompt, the agent environment, the run row, the spawn with the power request held, the stream, the exit, the session's commit range. In worktree mode the agent runs under a copy of the session shim (`bosun-shim`, [`find_shim`], [`session::install_shim`]) capped at the item's remaining wall-clock budget; the shim's `process` row is written before the spawn and holds its pid once it runs and how far its output has been read; the session outlives the loop that started it, and a graceful stop ([`Signal::Detach`], E22) leaves it running for the next daemon to re-attach. The run row records the head the session started from |
//! | (after a session) | the process sweep ([`sweep`], E12): with `repo.<name>.sweep`, the listed processes that started during the attempt are killed, reported and noted on the item before the session's event is applied; nothing for a session a graceful stop left running |
//! | `Kill` | the running task's kill signal ([`Signal::Kill`]); for a blocking question, after [`Options::question_grace`] |
//! | `CheckPreconditions` | the guards of #59 ([`guards`]: protected paths, new ignored files, git's own configuration), then the verdict preconditions of `bosun-git` |
//! | `RunVerdict` | the verdict task ([`verdict`]): always the snapshot's command |
//! | `Land` | without `repo.<name>.worktree`: nothing to push; it never waits for the board. In worktree mode, `local` and `merge`: the landing task ([`landing`]): rebase onto the target's head, the verdict again on a rebased head, the commit to land, the fetch into the user's repository and its fast-forward (deferred while the checkout of the target is dirty or busy); `pr`: the same up to the verified head, then the push of the item's branch and its pull request ([`forge`]) |
//! | `Project`, `Comment`, `Report` | the store's outbox, written with the transition; sent by the drainer ([`outbox`]) |
//!
//! Long effects run as tasks that report back an [`Event`]; the loop applies it like any
//! other, so a stale report (the item moved on meanwhile) takes no arrow.
//!
//! # What changes during a run
//!
//! The board is polled every [`Options::poll`]: an edited, added or reordered card takes effect
//! at the next poll. A user's action on a daemon-owned card is a command ([`commands`]): cancel,
//! start over, retry, the `restart` label, a manual Done; anything else is reverted. A claimed item runs from its snapshot: a body edit applies only at its next
//! claim. The configuration arrives through a watch channel ([`crate::config_watch`]); a change
//! of the repository's configuration hash or its policy hash while an item is in flight sends
//! the item to Needs you (#2).
//!
//! # The checkout
//!
//! Stage 1 works in the repository's main checkout, on the branch HEAD is on at claim. A Done
//! item leaves its commits there. An item that ends anywhere else has its work saved under
//! `refs/bosun/items/<item>` (uncommitted changes as one extra commit) and the checkout is
//! reset to the item's base, so the next item starts from a clean tree on the claim branch.
//!
//! With `repo.<name>.worktree` (#8, E19), and only then, the item runs in its own worktree off
//! the daemon's clone instead ([`workspace`], opened at claim): the session, the guards and the
//! preconditions run there ([`Claimed::workdir`]), while the identity checks still look at the
//! user's repository. The clean tree is not a precondition there: what the session left
//! uncommitted is noted (`uncommitted`), and every verdict run judges the commit, in a
//! throwaway checkout of the worktree's head, set up and closed again ([`verdict`]). The
//! verdict on the base commit at claim still runs in the item's fresh worktree. The user's
//! checkout is captured at claim and compared
//! before every verdict ([`checkout`], E4 as amended by E21). A passing verdict run records the
//! commit it judged; landing ([`landing`], E2, E14) rebases the item onto the target's head,
//! has the rebased head verified again, and fast-forwards the target in the user's repository
//! (its clean checkout with it), so a Done item's work is on the target. The target the daemon
//! moves in its clone, and in the user's repository, is taken into the claim's base and the
//! capture of the user's checkout, and the item's own commits start at the merge base of its
//! head and the target ([`git::item_base`]; in `pr` mode the forge's target, E28, [`base_ref`]),
//! so neither the next attempt nor a restarted daemon
//! takes landing for tampering, nor a person's commits for the agent's. Every item ends with
//! its worktree closed; one that is not Done keeps its work in the clone under
//! `refs/bosun/items/<item>`.
//!
//! In the `pr` landing mode an item is Done when its pull request is open; the loop goes on
//! asking the forge about it every [`Options::pr_poll`] ([`pulls`]): merged is final and
//! releases its dependants (`blocked-by`), which wait until then (E6); closed unmerged is Needs
//! you with one comment.
//!
//! # Leases (#8)
//!
//! In worktree mode an item leases what its snapshot `needs`, plus the shared build's resource
//! (`worktree.shared_build`, E1), from the daemon's one [`crate::leases::Leases`]: inside the
//! claim task, before its worktree is opened and set up, so the setup and the verdict on the
//! base commit run under them, the loop stays responsive while it waits, and a kill withdraws
//! the request ([`hold_names`]). A claim that does not confirm releases them after its
//! worktree is closed. A confirmed item holds them through its sessions, verdicts, landing and
//! teardown, until it leaves the loop ([`Loop::finish`]), except while it waits (E24): it lets
//! go of them when it is Parked ([`Loop::apply`]), when its landing's fast-forward is
//! deferred and while a `pr` landing waits for an unreachable forge ([`landing`]). Each session and each verdict asks again ([`hold_leases`]): granted
//! at once to a holder of exactly that set, else filed all or nothing and awaited, its wait
//! written as new `lease_wait` rows. A fast-forward after a deferral takes none. A refusal (an
//! unknown resource, another set held: the configuration changed since the daemon started) is
//! [`Event::ConfigChanged`], not a failed attempt. A loop the store halts frees its item's
//! leases; a graceful stop keeps them journalled for the next daemon (E22). Lint admits the
//! configured resources only in worktree mode ([`lint_resources`]). Under a shared build every process started in a worktree gets the
//! directory, and the worktree's tracked files are touched first ([`workspace::enter`]).
//!
//! # Session slots (#9, #10)
//!
//! The loops of one identity's repositories compete for its session slots
//! ([`crate::slots`]): `identity.<name>.sessions` (default 1) items of the identity may be in
//! flight at once, and `repo.<name>.priority` (default 0, higher first, ties by name ascending)
//! orders the claims. It is an order of claims, not a share of a window: a loop claims only
//! when a slot is free, every other loop of the identity has ended a poll since it joined or
//! last gave its slot back, and no loop ordered before it wants a slot. **Behaviour change:**
//! with the default `sessions = 1`, repositories of one identity that used to run side by side
//! run one item at a time, the highest priority (then the first name) with a claimable card
//! first; `sessions = 2` (or more) lets that many items of the identity be in flight at once.
//!
//! The gate is the last step of a poll before the claim's row is written ([`Loop::schedule`]):
//! after the plan, the identity check and the probes. Refused, the card stays in Ready with
//! nothing written, the wait is logged once, and the loop *wants* a slot: it polls at the active
//! pace and keeps its claim on the next free slot over every loop ordered after it. Only that
//! wants: a poll that ends anywhere else (a board error, a refusal, no claimable card: every
//! card blocked, held, linted out or waiting on a failing probe) leaves the loop idle, holding
//! no lower loop back.
//!
//! A slot is held from the claim until the item leaves the loop ([`Loop::finish`]): a parked
//! item, a claim waiting for a lease and a deferred landing keep theirs; a `pr` item that is
//! Done and waits for its merge has left the loop and holds none. After a restart an item in
//! flight that recovery made current holds its slot again, even over the limit; a loop that
//! recovered nothing is unknown until its first poll ends, so no loop of the identity claims
//! before all of them have recovered and polled once (a recovery that keeps failing holds the
//! identity's claims back meanwhile). Nothing of another identity is consulted (#2).
//!
//! # Guards and trailers (#59, #99)
//!
//! Git's own configuration is recorded at claim, the ignored files before each attempt's first
//! session; both are stored on the attempt's row. Before the verdict, a protected path the
//! commits touched (unless the snapshot's `allow-protected` lists it), a new ignored file
//! outside the build directories or a change of git's configuration is Needs you with the
//! guard, and the verdict does not run. Every session's git gets the trailer hooks in its own
//! directory (`Item:`, `Run:`, `Session:` with the attempt's values); a commit without them is
//! a `trailer_missing` line of the report, one with other values fails the preconditions.
//!
//! # The board
//!
//! The queue a repository names is connected at the loop's first poll ([`board`]). A board
//! error that pauses the repository (`Setup`, `Scope`, another daemon's claim marker) holds
//! every claim for [`BOARD_RETRY`]; a rate limit holds them for its wait; a card that left the
//! board at claim cancels its item. The board is polled while an item is in flight too: a card
//! gone from it (deleted, transferred, converted) for two polls cancels the item and kills its
//! session ([`commands`], #65, #106). A Projects v2 board is read at the poller's pace ([`board::Pace`]):
//! 30 s while active, backing off to five minutes while idle.
//!
//! # Parking
//!
//! See [`park`]: a limit parks the item until its reset time on the loop's [`Clock`] and the
//! next tick past it resumes the session by id; a resume that fails resets the tree to the last
//! commit and starts a fresh session; an expired authentication is Needs you at once. None of
//! these counts, and the uncounted ones are capped (`daemon.park_cap`). A sleep (a gap between
//! ticks) revalidates the session's child; a dead one is a crash of the attempt.
//!
//! # Holds and budgets
//!
//! See [`hold`]: every step runs under the hold of [`crate::control::Control`] on the
//! repository (a pause, the kill switch, the daily cap); the kill switch kills the child in
//! flight as soon as it is thrown; the item's eqv and wall-clock caps are checked every few
//! ticks, and so are the automatic pause and the daily cap.
//!
//! # Not here
//!
//! The agent's calls are answered by [`crate::agent`] (#63) under the credential each session
//! is issued at spawn; a blocking question comes back here as [`Event::Question`].
//!
//! The `bosun-mcp` server and its handshake (#64).
//!
//! # Crash recovery
//!
//! See [`recover`]: at start, before the first claim and before the outbox drainer starts, the
//! items a previous daemon left in flight are recovered from the store: the user's commands on
//! the board first, then the surviving children reaped, then the lost work handed back to the
//! machine (resumed, verified again or landed again, uncounted).
//!
//! # The loop's files
//!
//! This file holds the [`Loop`] type, its fields and the types it keeps; its methods live in
//! submodules by concern (#297):
//!
//! - [`driver`]: construction, the run, the application of events and the effects performed.
//! - [`attempts`]: the claim's start, the session, the verdict, the landing and the
//!   preconditions between them.
//! - [`ending`]: an item's end, a task's report ([`Done`]), the tick, a removed repository,
//!   the revalidation after a sleep.
//! - [`planner`]: the poll, the session slots, the lint and the claim of the next card.
//! - [`leasing`]: the resource names of a card's needs, the leases held on them, and the
//!   guards of the preconditions.

mod artifact;
mod attempts;
pub(crate) mod board;
mod breaker;
mod census;
mod checkout;
mod claim;
mod commands;
mod driver;
mod ending;
mod forge;
mod git;
mod health;
mod hold;
mod identity;
mod landing;
mod leasing;
pub(crate) mod outbox;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "wired into repository selection in #324")
)]
mod own_board;
pub(crate) use own_board::{queue_card, queue_column, store_column};
mod park;
mod planner;
pub(crate) mod provider;
mod pulls;
mod quarantine;
mod recover;
mod reserve;
pub(crate) mod said;
mod session;
mod sweep;
#[cfg(test)]
mod tests;
pub(crate) mod timing;
mod verdict;
mod workspace;

pub(crate) use claim::static_lint;
pub(crate) use provider::DEFAULT_PROVIDER;
pub(crate) use session::settings_place;
pub(crate) use workspace::Disk;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bosun_api::EventBody;
use bosun_config::{Config, Identity, Repo};
use bosun_core::{
    Ctx, Effect, EffectKind, Event, Item, ItemId, Reason, Rules, SpawnMode, State, Stepped, step,
};
use bosun_proc::{Power, PowerGuard, Spawner};
use bosun_queue::{Card, Column, Cursor, Queue};
use bosun_store::{NewItem, Reader, StoredItem, Write, Writer};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::events::{self, Events};

pub(crate) use forge::{ForgeError, GhForge, output_within};
pub(crate) use identity::{GhLogins, Logins};
use leasing::guards;
pub(crate) use leasing::{
    hold_leases, hold_names, lease_names, lease_names_of, lint_resources, probe_names,
};
pub(crate) use park::{Alive, Clock, SystemClock};
pub(crate) use recover::next_boot;
pub(crate) use sweep::Live;

/// How long a session that asked a blocking question may go on before it is killed: time to
/// write down what it has (#7).
pub(crate) const QUESTION_GRACE: Duration = Duration::from_secs(10);

/// How often the daemon asks the forge about the open pull requests of Done items (#8).
pub(crate) const PR_POLL: Duration = Duration::from_mins(5);

/// How often a watch probes a resource instance after an item's lease on it ended (#206).
pub(crate) const WATCH_EVERY: Duration = Duration::from_secs(5);

/// How long after spawn a session's `bosun-mcp` has to call `agent.hello` (#64). The agent
/// CLI starts its MCP servers before its first turn; this leaves room for a slow start of the
/// CLI itself.
pub(crate) const HANDSHAKE: Duration = Duration::from_mins(1);

/// How long a board error that pauses the repository holds its claims before the board is
/// asked again (#99): the user fixes the board, the token or the other daemon meanwhile.
pub(crate) const BOARD_RETRY: Duration = Duration::from_mins(5);

/// The MCP server of agent sessions: `bosun-mcp` next to this executable (as `cargo install`
/// and a release archive place it), else on `PATH`, else the bare name, which the agent CLI
/// looks up itself; if it is not there, the handshake fails and says so.
pub(crate) fn find_mcp() -> PathBuf {
    let name = format!("bosun-mcp{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .filter(|p| p.is_file());
    sibling
        .or_else(|| {
            bosun_config::tools::find_program("bosun-mcp", std::env::var_os("PATH").as_deref())
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The session shim (`bosun-shim`, #8): next to this executable, else on `PATH`, else the bare
/// name (which the copy before a session then fails to find, and says so). Sessions run a copy
/// of it, never this file ([`session::install_shim`]): a running executable cannot be replaced
/// on Windows, and the shim outlives the daemon (E3).
pub(crate) fn find_shim() -> PathBuf {
    let name = format!("bosun-shim{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .filter(|p| p.is_file());
    sibling
        .or_else(|| {
            bosun_config::tools::find_program("bosun-shim", std::env::var_os("PATH").as_deref())
        })
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Starts an agent session of worktree mode through the session shim (#8): the seam through
/// which the scenario tests observe those spawns, as they wrap [`Deps::spawner`] for the rest.
pub(crate) trait ShimSessions: Send + Sync {
    /// Starts `spec` through `shim` with `dir` as the shim's session directory.
    ///
    /// # Errors
    ///
    /// As [`bosun_proc::shim::ShimSpawner::spawn_in`].
    fn spawn_in(
        &self,
        shim: &bosun_proc::shim::ShimSpawner,
        spec: &bosun_proc::ChildSpec,
        dir: &std::path::Path,
    ) -> std::io::Result<bosun_proc::Spawned>;
}

/// The daemon's [`ShimSessions`]: the shim spawner itself.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ThroughShim;

impl ShimSessions for ThroughShim {
    fn spawn_in(
        &self,
        shim: &bosun_proc::shim::ShimSpawner,
        spec: &bosun_proc::ChildSpec,
        dir: &std::path::Path,
    ) -> std::io::Result<bosun_proc::Spawned> {
        shim.spawn_in(spec, dir)
    }
}

/// The providers whose sessions commit through the `commit` tool in the daemon
/// ([`Options::commit_tool`], #299): Codex, whose sandbox refuses git's writes in the linked
/// worktree. Never `claude`.
pub(crate) const DAEMON_COMMIT_TOOL: &[&str] = &[provider::CODEX];

/// The fixed parts of one repository's loop.
pub(crate) struct Options {
    /// The repository's name in the configuration.
    pub(crate) repo: String,
    /// This daemon's stable id on boards (claim markers, #61).
    pub(crate) daemon_id: String,
    /// The agent CLI (`claude`, resolved on `PATH`); `None` refuses every claim. The program of
    /// the provider `claude` ([`provider::agent_of`]).
    pub(crate) agent: Option<PathBuf>,
    /// The Codex CLI (`codex`, resolved on `PATH` when the daemon started): the program of the
    /// provider `codex` ([`provider::agent_of`], #299). `None`: a Codex card is refused at
    /// lint, and a stored Codex claim's session dies at spawn as a missing `claude` does.
    pub(crate) codex: Option<PathBuf>,
    /// Test only in effect: the programs of providers other than `claude` whose sessions the
    /// Claude runner runs and reads, as a runner that does not assign session ids
    /// ([`provider::agent_of`], [`provider::AgentRunner`]), winning over the provider's own
    /// runner. Empty in the daemon; the scene harness serves `codex` with the fake agent here.
    pub(crate) providers: BTreeMap<String, PathBuf>,
    /// The identity's directory for session files (system prompt, MCP configuration) and the
    /// empty `gh` configuration of agent sessions.
    pub(crate) work_dir: PathBuf,
    /// How often the loop ticks: the board is polled and parked items are woken.
    pub(crate) poll: Duration,
    /// Whether board reads follow the poller's pace (#60, #106: every tick while an item is in
    /// flight, backing off while idle) rather than every tick: a Projects v2 board.
    pub(crate) idle_backoff: bool,
    /// How long a passed identity check before a claim is trusted.
    pub(crate) recheck: Duration,
    /// How long a session that asked a blocking question may go on before it is killed.
    pub(crate) question_grace: Duration,
    /// How often the open pull requests of items Done in the `pr` landing mode are asked
    /// about ([`pulls`]; [`PR_POLL`] in the daemon).
    pub(crate) pr_poll: Duration,
    /// The MCP server every session's configuration starts ([`find_mcp`]).
    pub(crate) mcp: PathBuf,
    /// The providers whose sessions' `bosun-mcp` offers the `commit` tool (`--commit-tool`,
    /// #299): those whose agent cannot commit itself. `codex` in the daemon
    /// ([`DAEMON_COMMIT_TOOL`]); never `claude`, whose sessions commit themselves. The scene
    /// harness sets it for a scene that commits through the tool.
    pub(crate) commit_tool: BTreeSet<String>,
    /// The session shim as found ([`find_shim`]); worktree-mode sessions run a copy of it.
    pub(crate) shim: PathBuf,
    /// The daemon's own directory (the operator token's and the lease journal's): the copies
    /// of the shim go under its `shim` directory.
    pub(crate) daemon_dir: PathBuf,
    /// The daemon's endpoint, which `bosun-mcp` connects to.
    pub(crate) endpoint: bosun_client::Endpoint,
    /// How long after spawn `bosun-mcp` has to say hello ([`HANDSHAKE`]).
    pub(crate) handshake: Duration,
    /// This start's boot number ([`recover::next_boot`], one per store); `None`: the loop
    /// records one itself before it recovers.
    pub(crate) boot: Option<u32>,
    /// How often a watch probes a resource instance after an item's lease on it ended
    /// ([`quarantine::watch`], #206): 5 s in the daemon.
    pub(crate) watch_every: Duration,
    /// Test only: a transition this returns an error for fails to be written, refused with it.
    #[cfg(test)]
    pub(crate) failpoint: Option<Failpoint>,
    /// Test only: changes to the system prompt file just before the runner reads it.
    #[cfg(test)]
    pub(crate) before_agent_command: Option<fn(&std::path::Path)>,
}

/// A transition write that fails on purpose (the failpoint test): `None` writes it, `Some(e)`
/// refuses it with `e`.
#[cfg(test)]
pub(crate) type Failpoint =
    Arc<dyn Fn(&bosun_core::Transition) -> Option<bosun_store::Error> + Send + Sync>;

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("repo", &self.repo)
            .field("daemon_id", &self.daemon_id)
            .field("agent", &self.agent)
            .field("work_dir", &self.work_dir)
            .field("poll", &self.poll)
            .finish_non_exhaustive()
    }
}

/// What the loop talks to.
pub(crate) struct Deps {
    pub(crate) reader: Reader,
    pub(crate) writer: Writer,
    pub(crate) events: Events,
    pub(crate) queue: Arc<dyn Queue + Send + Sync>,
    /// Whether the repository is public: the sticky report's verdict tails (#5, #111).
    pub(crate) visibility: Arc<board::Visibility>,
    /// Every child the loop starts, except the agent sessions of worktree mode.
    pub(crate) spawner: Arc<dyn Spawner>,
    /// The agent sessions of worktree mode, through the session shim (#8).
    pub(crate) sessions: Arc<dyn ShimSessions>,
    pub(crate) power: Arc<dyn Power>,
    pub(crate) logins: Arc<dyn Logins>,
    /// The agent credentials the API admits; each session is issued one (#63).
    pub(crate) credentials: crate::agent::Credentials,
    /// The clocks of park timers and of the sleep detector.
    pub(crate) clock: Arc<dyn Clock>,
    /// Whether a recorded child still runs, checked after a sleep.
    pub(crate) alive: Alive,
    /// Pauses, the kill switch and the daily cap (#67).
    pub(crate) control: crate::control::Control,
    /// The daemon's lease manager, shared by every repository's loop (#8).
    pub(crate) leases: Arc<crate::leases::Leases>,
    /// The waiting cards of every repository, which the loop sets after each plan (#5).
    pub(crate) blockers: Arc<crate::blockers::Blockers>,
    /// The trees every repository's loop runs, shared as the lease manager is: the process
    /// sweep spares them (#2). [`Loop::new`] makes [`Deps::spawner`] and [`Deps::sessions`]
    /// guard theirs in it.
    pub(crate) live: Arc<sweep::Live>,
    /// The free space of the disk floor of worktree mode (#8): the system's
    /// ([`workspace::Disk`]) in the daemon.
    pub(crate) free_space: Arc<dyn bosun_git::worktree::FreeSpace + Send + Sync>,
    /// The pull requests of the `pr` landing mode (#8): `gh` ([`GhForge`]) in the daemon.
    pub(crate) forge: Arc<dyn forge::Forge>,
    /// The timing of each attempt's steps (#255), in memory only.
    pub(crate) timings: Arc<timing::Timings>,
}

impl fmt::Debug for Deps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Deps").finish_non_exhaustive()
    }
}

/// What the loop and its tasks share.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) options: Options,
    pub(crate) deps: Deps,
    /// The worktrees and setup children of this loop's own, for the sweep (#8).
    pub(crate) worktrees: workspace::Registry,
    /// A startup snapshot held only by the mutant that ignores preset reloads.
    presets_at_start: Option<BTreeMap<String, bosun_config::Preset>>,
}

impl Shared {
    fn presets_for<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> &'a BTreeMap<String, bosun_config::Preset> {
        self.presets_at_start.as_ref().unwrap_or(&identity.presets)
    }

    fn publish(&self, body: EventBody) {
        self.deps.events.publish(body);
    }

    /// Logs a problem of the repository and publishes it as `board_sync_error`.
    fn trouble(&self, error: impl Into<String>) {
        let error = error.into();
        crate::log::log!("bosund: repository {}: {error}", self.options.repo);
        self.publish(EventBody::BoardSyncError {
            repo: self.options.repo.clone(),
            error,
        });
    }
}

/// The repository and its identity in `config`.
pub(crate) fn lookup<'a>(config: &'a Config, repo: &str) -> Option<(&'a Repo, &'a Identity)> {
    let repo = config.repos.get(repo)?;
    let identity = config.identities.get(&repo.identity)?;
    Some((repo, identity))
}

/// Whether `stored` is an item of the configured repository `name` (`repo`): its row has that
/// name, wherever its path is now (a moved repository keeps its items, #132). A row without a
/// name (nothing registered it by name yet) is matched by its path.
pub(crate) fn of_repo(stored: &StoredItem, name: &str, repo: &Repo) -> bool {
    // Mutant (`mutant_store_repo_by_path`): items are matched by path, so a moved repository's
    // items are lost to its loop.
    if bosun_mutant::mutant!("mutant_store_repo_by_path") {
        return stored.repo == repo.key;
    }
    match &stored.repo_name {
        Some(stored_name) => stored_name == name,
        None => stored.repo == repo.key,
    }
}

/// The item id of card `n` of repository `repo`: unique across repositories.
pub(crate) fn item_id(repo: &str, card: bosun_queue::ItemId) -> ItemId {
    ItemId::new(format!("{repo}#{}", card.0))
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Runs `f` on the blocking pool; a panic in it is a panic here.
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(value) => value,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// What the claim found, beyond the machine's item.
#[derive(Debug, Clone)]
pub(crate) struct Claimed {
    /// The snapshot the item runs from: its verdict, prose and inlined comments.
    pub(crate) snapshot: bosun_queue::Snapshot,
    /// The repository used to open or recover the claim, available during repository removal.
    repo_at_claim: Repo,
    /// Where the item's files are: its worktree in worktree mode, else the repository's
    /// checkout (`repo.path`). The session, the guards, the preconditions and the verdict run
    /// here; the identity checks look at `repo.path` (#2).
    pub(crate) workdir: PathBuf,
    /// Worktree mode (#8, E19): the item's worktree and the user's checkout at claim.
    pub(crate) worktree: Option<ItemWorktree>,
    /// The working directory at claim, for the preconditions. In worktree mode its refs follow
    /// the target when landing moves it ([`landing`]).
    pub(crate) base: bosun_git::Base,
    /// Git's own configuration at claim, for the guards (#59).
    pub(crate) git_config: bosun_git::GitConfig,
    /// The repository's configuration hash at claim.
    pub(crate) repo_hash: String,
    /// The repository's policy hash at claim.
    pub(crate) policy_hash: String,
    /// The preset, model and effort its sessions ask for (#9), resolved at claim.
    pub(crate) asked: session::Asked,
}

/// An item's worktree off the daemon's clone (#8), with the user's checkout as captured at
/// claim (E4, E21).
#[derive(Debug, Clone)]
pub(crate) struct ItemWorktree {
    /// The repository's workspace at claim: what closes the worktree.
    pub(crate) workspace: workspace::Workspace,
    /// The worktree: its directory is [`Claimed::workdir`].
    pub(crate) worktree: bosun_git::worktree::Worktree,
    /// The user's checkout at claim, compared before every verdict; its target follows
    /// landing.
    pub(crate) user: checkout::UserCheckout,
    /// The branch the item started from and lands on (a bare name): `landing.target`, else
    /// the branch the user's checkout was on at claim.
    pub(crate) target: String,
    /// The clone's ref of [`Self::target`] the item started from, is rebased onto and has its
    /// own commits counted from ([`base_ref`]).
    pub(crate) base_ref: String,
}

/// The ref of the daemon's clone that an item of `repo` landing on `target` is based on, rebased
/// onto and compared with: the forge's target in `pr` mode (E28,
/// [`landing::forge_target_ref`]), else `refs/heads/<target>`, which follows the user's branch
/// (E2, E14).
pub(crate) fn base_ref(repo: &Repo, target: &str) -> String {
    // Mutant (`mutant_loop_pr_based_on_local_target`): the user's local target in `pr` mode too.
    if repo.landing.mode == bosun_config::LandingMode::Pr
        && !bosun_mutant::mutant!("mutant_loop_pr_based_on_local_target")
    {
        landing::forge_target_ref(target)
    } else {
        format!("refs/heads/{target}")
    }
}

/// The branch `repo`'s items land on: `landing.target`, else the branch of the user's
/// checkout `user` (captured at claim). `None` for a detached HEAD without `landing.target`.
pub(crate) fn landing_target(repo: &Repo, user: &bosun_git::Base) -> Option<String> {
    repo.landing.target.clone().or_else(|| {
        user.branch
            .as_deref()
            .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_owned())
    })
}

/// How a claim task ended.
#[derive(Debug)]
pub(crate) enum ClaimOutcome {
    /// Claimed and snapshotted.
    Confirmed(Box<Claimed>),
    /// The user moved the card meanwhile; the user wins.
    Lost,
    /// The card fails lint (static, or its verdict passes on the base commit).
    Lint(Vec<String>),
    /// The claim could not be carried out; the item goes back to Ready.
    Failed(String),
    /// The worktree's `setup` command failed (#8): Needs you, not a failed attempt.
    Setup(String),
    /// The board refused the claim ([`Loop::board_error`] says what follows).
    Board(bosun_queue::QueueError),
}

/// What a task reports to the loop.
#[derive(Debug)]
pub(crate) enum Done {
    Claim {
        item: ItemId,
        outcome: ClaimOutcome,
    },
    Event {
        item: ItemId,
        event: Event,
        /// The failing test names of a verdict run that did not pass.
        failing: Vec<String>,
        /// How the session ended, for the fast-death breaker ([`breaker`]): from the session
        /// task, for a session it spawned or attached; `None` from every other task.
        session: Option<breaker::SessionEnd>,
    },
    /// Landing moved the target (#8): what the item's preconditions and the checkout guard
    /// compare with from now on. Sent before the landing's event.
    Followed {
        item: ItemId,
        claimed: Arc<Claimed>,
    },
}

/// What the loop tells a running task (#8, E22): go on, end (the kill), or let go of what runs
/// on by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signal {
    /// Go on.
    Run,
    /// End: the task kills what it started and reports its end. Every kill but the loop's
    /// graceful stop.
    Kill,
    /// The daemon stops gracefully (uninstall, upgrade): a session under its shim is left
    /// running with its `process` row and its files, for the next daemon to re-attach (E22,
    /// E3), and its task returns without an event. Every other task takes it for [`Kill`].
    ///
    /// [`Kill`]: Signal::Kill
    Detach,
}

/// A running effect: its kill signal and its task, aborted when this is dropped: a loop that
/// is dropped (its own task aborted) drops what its tasks hold, children and all.
#[derive(Debug)]
struct Task {
    kill: watch::Sender<Signal>,
    handle: JoinHandle<()>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// The item in flight.
#[derive(Debug)]
struct Current {
    item: Item,
    /// The card as the last poll saw it, for the claim.
    card: Card,
    claimed: Option<Arc<Claimed>>,
    task: Option<Task>,
    /// Held from the claim until the item leaves the loop (in a mutex only to be `Sync`).
    power: Option<std::sync::Mutex<PowerGuard>>,
    /// The failing tests of the current attempt's first verdict run, for `flaky_test`.
    failing: Vec<String>,
    /// The running session's child, for the wake check.
    child: park::ChildSlot,
    /// When this loop parked the item, on the same clock as the reset timer.
    parked_since_ms: Option<i64>,
    /// The ignored files before the first session of the attempt numbered here (#59).
    ignored: Option<(u32, Arc<bosun_git::Ignored>)>,
    /// How many times in a row the landing reported one head rebased in one attempt (#8):
    /// shared with the landing task, which refuses at [`landing::REBASED_LIMIT`].
    rebased: Arc<std::sync::Mutex<Option<landing::Streak>>>,
    /// Whether the census's unknown `allow-census` names were logged for this item (#7).
    census_logged: bool,
}

impl Current {
    /// The attempt in flight, or the one its claim is preparing.
    fn timing_attempt(&self) -> u32 {
        self.item
            .attempt
            .as_ref()
            .map_or(self.item.attempts + 1, |a| a.number)
    }
}

/// A lint result, cached per card body and labels and per configuration.
#[derive(Debug, Clone)]
struct Linted {
    body: String,
    /// The card's labels: a label edit alone may make or end two preset labels (#9).
    labels: Vec<String>,
    /// The configuration it was linted under: a reload sends a new one, and a provider's
    /// refusal reads the repository and its identity (#299).
    config: Arc<Config>,
    claimable: bool,
    findings: Vec<String>,
    blockers: Vec<bosun_queue::ItemId>,
    /// The contract's `needs`: what the probes before a claim are of (#8).
    needs: Vec<String>,
    /// The provider the card's sessions would run under ([`provider::of_card`]): what its
    /// account holds are checked for before a claim (#299).
    provider: String,
}

/// Why a loop ended ([`Loop::run_to_end`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// Its repository left the configuration and nothing of it was in flight or waited to be
    /// sent ([`Loop::check_removed`], #10).
    Removed,
    /// Any other end: the store halted it, or the daemon stops.
    Other,
}

/// The loop of one repository.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent conditions of one loop, not states of one machine"
)]
pub(crate) struct Loop {
    shared: Arc<Shared>,
    config: watch::Receiver<Arc<Config>>,
    current: Option<Current>,
    done_tx: mpsc::UnboundedSender<Done>,
    done_rx: mpsc::UnboundedReceiver<Done>,
    cursor: Option<Cursor>,
    lints: BTreeMap<u64, Linted>,
    /// The last identity check before a claim and when it ran.
    checked: Option<(Instant, Result<(), String>)>,
    /// The last claim refusal logged: a refusal is logged when it starts and when its text
    /// changes, not at every poll (#186).
    refused: said::Said,
    /// No claim before this (after a failed claim).
    backoff: Option<Instant>,
    /// More than one item of this repository was in flight at start; the user sorts it out.
    waiting: bool,
    /// Crash recovery has run ([`recover`]); nothing is claimed or sent before.
    recovered: bool,
    /// Held until recovery has ended: while any loop holds one, an unknown agent credential is
    /// refused as retryable (#8, E10). A re-attached session takes it and drops it once its
    /// credential is admitted again.
    recovering: Option<crate::agent::Recovering>,
    /// The store failed a write or read the loop cannot go on without (any refusal of a
    /// transition but a stale one, #132): the loop stops.
    halted: bool,
    /// The sleep detector.
    gaps: park::Gaps,
    /// Holds and budgets.
    watch: hold::Watch,
    /// Wakes on every change of the control state.
    control: watch::Receiver<u64>,
    /// The outbox drainer's wake-up and what it renders from the board.
    board: Arc<outbox::Board>,
    /// Items whose `restart` label was acted on and is still on the card.
    restarts: BTreeSet<ItemId>,
    /// Items whose card the last poll did not see: a second poll without it is a cancel.
    absent: BTreeSet<ItemId>,
    /// When the board is read next (#106).
    pace: board::Pace,
    /// The poll of the open pull requests of Done items (#8).
    pulls: pulls::Watch,
    /// The fast-death breaker's streak, across items ([`breaker`]).
    streak: breaker::Streak,
    /// The item the loop last claimed, and when (ms), when it has claimed one since it last
    /// queued the `ready_drained` notice (#9): the next poll with nothing claimable queues it.
    claimed_since_drained: Option<(ItemId, i64)>,
    /// The repository and its identity as the last poll that resolved them saw them: a lease
    /// released after the repository left the configuration (#186) is watched with them (#206).
    known: Option<(Repo, Identity)>,
    /// Since when (wall ms) the repository has been missing from the configuration (#10):
    /// `None` while it is configured.
    gone_since: Option<i64>,
    /// The repository is removed and nothing of it is in flight or waits to be sent
    /// ([`crate::loops::may_end`]): the loop stops.
    removed: bool,
    /// The loop's seat in its identity's session slots (#9, #10); `None` when the repository
    /// or its identity was not configured at start (the loop claims nothing then).
    seat: Option<crate::slots::Seat>,
    /// This poll reached the claim and only the session slots refused it.
    slot_wanted: bool,
    /// The current wait for a slot has been logged.
    slot_said: bool,
}

/// Aborts its task when dropped: the drainer ends with its loop.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl fmt::Debug for Loop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loop")
            .field("repo", &self.shared.options.repo)
            .field("current", &self.current.as_ref().map(|c| &c.item))
            .finish_non_exhaustive()
    }
}
