//! One agent session (#7, #62): the fail-closed checks, the prompt, the agent environment, the
//! run row before the spawn, the stream, the exit and the session's commit range.
//!
//! The session's files (the system prompt and the MCP configuration, which holds the session's
//! credential) are written to the daemon's work directory, never into the working tree, and the
//! MCP configuration is readable by the user only: on Windows its DACL admits the user alone
//! (`bosun_proc::pipe::OwnerOnly`), on Unix it is mode 0600 in a 0700 directory. Both are removed
//! when the session ends, however it ends.
//!
//! The session's standard output is also kept on disk while it runs ([`tail_path`], outside
//! the session's directory) and removed when the session task ends: a daemon that dies leaves
//! it, and crash recovery (#68) classifies the lost session from its tail.
//!
//! The handshake (#64): `bosun-mcp` must call `agent.hello` within [`Options::handshake`] after
//! the spawn. A session that has not by then, or that ends without it, is killed and reported as
//! [`Event::NoHandshake`]: the agent CLI would otherwise run on without its tools.
//!
//! # Under the session shim (#8)
//!
//! In worktree mode (E19), and only there, the agent runs under the session shim: a copy of
//! `bosun-shim` at a path named by the binary's digest ([`install_shim`], E3), in a directory
//! of its own under the session's (`shim-s<spawn>`), with the prompt in the shim's stdin file
//! (E17) and the item's remaining wall-clock budget as the shim's cap ([`shim_cap`], E9). The
//! shim is recorded in `process`: the row (its record, the digest of the session's credential)
//! is written before the spawn, so no shim runs that no row names, and the shim's pid and start
//! time are filled in from its record after it ([`Write::ProcessStarted`]); a spawn that fails
//! marks the row gone. How far its output has been read, in whole lines, is written to that row
//! at most once a second and at the end (E18). While the item holds leases, the shim is on its
//! journal entry (E16). A session the shim capped is reported as [`Event::BudgetExceeded`].
//! Dropping the session task leaves the session running: only the daemon's kill ends it.
//! Without `repo.<name>.worktree` the agent is a plain child of [`Deps::spawner`] and dies with
//! the daemon, as in stage 1.
//!
//! A graceful stop of the daemon detaches (E22): the task's signal is
//! [`Signal::Detach`](super::Signal::Detach), and a session under its shim stops reading,
//! writes its offsets once more, drops its credential and returns without an event. Its tree is
//! not killed, and its run's end, its row's `gone`, the lease journal's shim and its files
//! (the session's directory, the shim's record and output, the tail) all stay: the next daemon
//! finds what a crash leaves and re-attaches it. A session of a stage-1 repository takes
//! `Detach` for a kill.
//!
//! The run row records HEAD when the session started ([`RunStart::start_sha`]): the start of
//! the session's commit range, for this daemon and for one that re-attaches it.
//!
//! A session is run in two parts: [`session`] prepares and spawns it, and a follower reads it
//! to its end (both streams, the live entries, the tail, the exit's classification, the run's
//! end and its commit range, the offsets). A daemon restarted while a session ran under its
//! shim calls the follower through [`attach`] (#8, E3): what it needs is rebuilt from the store
//! and the disk, never a new run row or session id, and there is no handshake to wait for.
//!
//! # Session ids (#299)
//!
//! bosun gives every session its own id ([`new_session_id`]; a resume keeps its last run's):
//! it names the session's directory, its credential's binding, its tail file, the run row's
//! `session_key` and the `Session:` trailer, whatever the runner. A runner that takes it
//! ([`Runner::assigns_session_id`], Claude) makes it the provider's id too: a resume names it,
//! and an id the stream reports otherwise is only logged. A runner whose CLI assigns its own
//! (Codex's thread id) is bound to the id its session reports ([`ProviderBinding`]): stored on
//! the run row (`provider_session`) the first time a line reports it, read again from the whole
//! tail when a restarted daemon re-attaches the session or classifies a lost one, and the id a
//! resume names ([`resumed_ids`]); the resume's own row is bound to it before the spawn. A
//! resume whose last run never reported one is no resume: the machine gets `resume_failed` and
//! starts a fresh session, uncounted, nothing spawned. A session that reports another id than
//! the one it is bound to is killed, and its end is a crash whose reason names both: a provider
//! session is never re-bound.
//!
//! One provider session is never driven by two spawns at once: its id is read only from the
//! item's own runs, and an item has at most one session task at a time: a repository's loop
//! holds one current item with one task (`Loop::current`), its machine emits a `Spawn` only
//! after the previous session's end, and a re-attach after a restart takes the place of the
//! spawn. No further check is needed.
//!
//! [`Options::handshake`]: super::Options::handshake
//! [`Deps::spawner`]: super::Deps::spawner

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bosun_api::{EventBody, OutputStream};
use bosun_config::{Budget, CardKeys, Config, Place, Preset, Repo, Settings, resolve};
use bosun_core::{Ctx, Event, Exit, Item, ItemId, Rules, SpawnMode, Stepped, step};
use bosun_git::{Git, Hooks, Trailers};
use bosun_proc::ChildSpec;
use bosun_proc::shim::{Record, ShimSpawner, session_record};
use bosun_runner::claude::{mcp_config, session_settings};
use bosun_runner::{
    BackgroundTasks, Denial, LiveEntry, McpServer, ProcessExit, Runner, SessionContext, SessionId,
    Tail, ToolPolicy, prompt,
};
use bosun_store::{
    DenialSource, DeniedCall, LimitWindow, NewProcess, ProcessRow, RunCommits, RunDenials, RunEnd,
    RunRow, RunStart, WindowSource, Write,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

use super::breaker::SessionEnd;
use super::park::ChildSlot;
use super::timing::Step;
use super::verdict::killed;
use super::{Claimed, Shared, Signal, blocking, git, identity, lookup, now_ms, workspace};
use crate::agent::{Binding, CommitEnv, Recovering, Tool, tool_of};
use crate::events;
use crate::leases::Holder;

mod command_guard;
use command_guard::Guard;

/// How long the output is still read after the session's process ended.
const DRAIN: Duration = Duration::from_secs(2);

/// How long an overload or a short rate limit parks the item before its session is resumed
/// (#10): the CLI has already retried the request itself before it gave up, so minutes, not the
/// default backoff of a window limit.
pub(crate) const BUSY_BACKOFF: Duration = Duration::from_mins(2);

/// The shim's cap when no wall-clock budget is configured (E9: the shim is a deadman).
pub(crate) const SHIM_CAP_UNBUDGETED: Duration = Duration::from_hours(24);

/// How often, at most, the offsets of a shim's output are written to its `process` row (E18).
const OFFSETS_EVERY: Duration = Duration::from_secs(1);

/// How long the session task waits, at its end, for the shim to exit before its directory is
/// removed.
const SHIM_EXIT: Duration = Duration::from_secs(5);

/// The session shim's wall-clock cap (E9) is the item's effective wall-clock budget minus the
/// active time it has `used`, or zero once the budget is spent. With no budget, the cap is
/// [`SHIM_CAP_UNBUDGETED`].
pub(crate) fn shim_cap(budget: Option<Duration>, used: Duration) -> Duration {
    if bosun_mutant::mutant!("mutant_loop_shim_cap_unbounded") {
        // Mutant (`mutant_loop_shim_cap_unbounded`): the shim is capped at a day, whatever
        // the budget.
        return SHIM_CAP_UNBUDGETED;
    }
    budget.map_or(SHIM_CAP_UNBUDGETED, |budget| budget.saturating_sub(used))
}

/// The file name of the shim binary.
fn shim_name() -> String {
    format!("bosun-shim{}", std::env::consts::EXE_SUFFIX)
}

/// The copy of the shim at `found` that sessions run (E3): `<daemon_dir>/shim/<the first 16
/// hex digits of its SHA-256>/bosun-shim[.exe]`, made unless it exists already (copied to a
/// temporary name in the same directory, then renamed). The daemon's own `found` stays
/// replaceable while a session runs, and a session started by an older daemon keeps its copy.
///
/// # Errors
///
/// When `found` cannot be read or the copy cannot be made.
pub(crate) fn install_shim(found: &Path, daemon_dir: &Path) -> Result<PathBuf, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if bosun_mutant::mutant!("mutant_loop_shim_in_place") {
        // Mutant (`mutant_loop_shim_in_place`): the shim runs from where it was found.
        return Ok(found.to_owned());
    }
    let bytes = std::fs::read(found).map_err(|e| format!("{}: {e}", found.display()))?;
    let digest = Sha256::digest(&bytes);
    let hex = digest[..8].iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let dir = daemon_dir.join("shim").join(hex);
    let name = shim_name();
    let path = dir.join(&name);
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let temp = dir.join(format!(
        "{name}.{}-{}.copying",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    // `copy` keeps the permissions, so the copy is executable where the original is.
    std::fs::copy(found, &temp).map_err(|e| format!("{}: {e}", temp.display()))?;
    match std::fs::rename(&temp, &path) {
        Ok(()) => Ok(path),
        // Another loop made the same copy meanwhile (it may be running already).
        Err(_) if path.is_file() => {
            std::fs::remove_file(&temp).ok();
            Ok(path)
        }
        Err(e) => {
            std::fs::remove_file(&temp).ok();
            Err(format!("{}: {e}", path.display()))
        }
    }
}

/// The bytes of `line` that count toward a stream's offset (E18): a whole line, its end
/// included; nothing of a line cut short.
fn whole_line(line: &[u8]) -> u64 {
    if line.last() == Some(&b'\n') {
        u64::try_from(line.len()).unwrap_or(u64::MAX)
    } else {
        0
    }
}

/// The session's shim, once it runs: its row and how far its output has been read.
struct ShimRun {
    record: PathBuf,
    shim: bosun_proc::ProcessKey,
    /// The offsets last written to the row.
    written: (u64, u64),
    written_at: Instant,
}

impl ShimRun {
    /// Writes the offsets `read` to the row, unless they are what it holds; `force`: whatever
    /// the time since the last write, else only [`OFFSETS_EVERY`] after it.
    async fn offsets(&mut self, shared: &Shared, read: (u64, u64), force: bool) {
        if bosun_mutant::mutant!("mutant_loop_drop_shim_offsets") {
            // Mutant (`mutant_loop_drop_shim_offsets`): the offsets are never written.
            return;
        }
        if read == self.written || (!force && self.written_at.elapsed() < OFFSETS_EVERY) {
            return;
        }
        let write = Write::ProcessOffsets {
            record_path: self.record.to_string_lossy().into_owned(),
            stdout: read.0,
            stderr: read.1,
        };
        if let Err(e) = shared.deps.writer.write(vec![write]).await {
            shared.trouble(format!("the offsets of {}: {e}", self.record.display()));
        }
        self.written = read;
        self.written_at = Instant::now();
    }
}

/// What a session task ends with: its event, and how its session ended for the fast-death
/// breaker (`None` when no session was spawned or attached). `None` when the session was
/// detached at a graceful stop (E22): there is no event.
pub(crate) type Ended = Option<(Event, Option<SessionEnd>)>;

/// A deliberate stop that uses the machine's existing resume or crash transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuardEnd {
    Resume,
    Exhausted,
}

impl GuardEnd {
    /// A written guard end survives a restart before its state transition.
    pub(super) fn from_run(run: &RunRow) -> Option<Self> {
        run.resume_note.as_ref()?;
        match run.exit? {
            Exit::Limit { .. } => Some(Self::Resume),
            Exit::Crash => Some(Self::Exhausted),
            _ => None,
        }
    }

    pub(super) fn step(self, item: &Item, event: &Event, mut ctx: Ctx) -> Option<Stepped> {
        if self == Self::Resume {
            return step(item, event, &ctx);
        }
        // The fourth refusal exhausts this attempt's crash retries. Recovery replays a
        // recorded guard crash as the crash that ended the attempt.
        ctx.rules.crash_retries = 0;
        if let Event::Restarted { boot, .. } = event
            && *boot > item.boot
        {
            let attempt = item.attempt.as_ref()?;
            let event = Event::Exited {
                attempt: attempt.number,
                spawn: attempt.spawn,
                exit: Exit::Crash,
                text: String::new(),
            };
            let mut stepped = step(item, &event, &ctx)?;
            stepped.item.boot = *boot;
            return Some(stepped);
        }
        step(item, event, &ctx)
    }
}

/// Which session this is.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub(crate) item: ItemId,
    pub(crate) attempt: u32,
    pub(crate) spawn: u32,
    pub(crate) mode: SpawnMode,
    /// Where the session's child is recorded while it runs, for the wake check (#66).
    pub(crate) child: ChildSlot,
    /// The session shim's wall-clock cap, in worktree mode ([`shim_cap`]).
    pub(crate) shim_cap: Duration,
}

impl Run {
    fn exited(&self, exit: Exit) -> Event {
        Event::Exited {
            attempt: self.attempt,
            spawn: self.spawn,
            exit,
            text: String::new(),
        }
    }
}

/// A new session id: 16 bytes from a hash of the time, the process, a counter and the run.
fn new_session_id(run: &Run) -> SessionId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(run.item.0.as_bytes());
    hasher.update(run.attempt.to_le_bytes());
    hasher.update(run.spawn.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    SessionId::from_random_bytes(bytes)
}

/// The machine's exit for the runner's `exit`, at `now_ms` (the loop's clock): an overload or a
/// short rate limit parks as a limit (uncounted, resumed by id) until `now_ms` plus
/// [`BUSY_BACKOFF`].
pub(crate) fn exit_of(exit: &bosun_runner::Exit, now_ms: i64) -> Exit {
    match *exit {
        bosun_runner::Exit::Ok => Exit::Ok,
        // Mutant: the loop reports a limit as a crash, which counts once retried (#7).
        bosun_runner::Exit::Limit { .. } if bosun_mutant::mutant!("mutant_loop_limit_counts") => {
            Exit::Crash
        }
        // Mutant (`mutant_loop_busy_parks_default_backoff`): they park for the default backoff.
        bosun_runner::Exit::Overloaded | bosun_runner::Exit::RateLimited
            if bosun_mutant::mutant!("mutant_loop_busy_parks_default_backoff") =>
        {
            Exit::Limit { reset_ms: None }
        }
        bosun_runner::Exit::Overloaded | bosun_runner::Exit::RateLimited => Exit::Limit {
            reset_ms: Some(
                now_ms.saturating_add(i64::try_from(BUSY_BACKOFF.as_millis()).unwrap_or(i64::MAX)),
            ),
        },
        bosun_runner::Exit::Limit { reset, .. } => Exit::Limit {
            reset_ms: reset.and_then(epoch_ms),
        },
        // Mutant: an expired authentication is retried like a crash.
        bosun_runner::Exit::Auth if bosun_mutant::mutant!("mutant_loop_auth_retries") => {
            Exit::Crash
        }
        bosun_runner::Exit::Auth => Exit::Auth,
        // A runner never reads a question from output; it is an MCP call (#63).
        bosun_runner::Exit::Question | bosun_runner::Exit::Crash { .. } => Exit::Crash,
    }
}

/// `t` in milliseconds since the epoch; `None` before the epoch or out of range.
fn epoch_ms(t: SystemTime) -> Option<i64> {
    t.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}

/// The account's window the runner's `exit` ran into, first seen at `now_ms` (the loop's clock)
/// (#10): only a window limit with a reset is one, of the window the provider named (`other`
/// when it named none), as reported. A limit without a reset (the default backoff), an
/// overload, a short rate limit and every other exit are none. The window is `provider`'s, the
/// claim's (#299).
pub(crate) fn window_of(
    exit: &bosun_runner::Exit,
    provider: &str,
    now_ms: i64,
) -> Option<LimitWindow> {
    match exit {
        bosun_runner::Exit::Limit {
            reset: Some(reset),
            window,
        } => Some(LimitWindow {
            provider: provider.to_owned(),
            kind: window.clone().unwrap_or_else(|| "other".to_owned()),
            start_ms: now_ms,
            reset_ms: epoch_ms(*reset)?,
            source: WindowSource::Reported,
        }),
        // Mutant (`mutant_loop_busy_is_window`): an overload or a short rate limit is a window
        // that resets with its backoff.
        bosun_runner::Exit::Overloaded | bosun_runner::Exit::RateLimited
            if bosun_mutant::mutant!("mutant_loop_busy_is_window") =>
        {
            Some(LimitWindow {
                provider: provider.to_owned(),
                kind: "other".to_owned(),
                start_ms: now_ms,
                reset_ms: now_ms
                    .saturating_add(i64::try_from(BUSY_BACKOFF.as_millis()).unwrap_or(i64::MAX)),
                source: WindowSource::Reported,
            })
        }
        _ => None,
    }
}

/// A window limit with a reset still ahead of `now_ms` is the account's, not the repository's
/// (#10, #2 rule 3): it holds every repository of `identity` that runs the window's provider
/// until the reset. Nothing is published; the item that hit it parks until the reset as before.
pub(crate) fn hold_account(shared: &Shared, identity: &str, window: &LimitWindow, now_ms: i64) {
    // Mutant (`mutant_loop_limit_not_shared`): only the item that hit the limit parks.
    if window.reset_ms <= now_ms || bosun_mutant::mutant!("mutant_loop_limit_not_shared") {
        return;
    }
    shared
        .deps
        .control
        .set_limit(identity, &window.provider, window.reset_ms);
    crate::log::log!(
        "bosund: identity {identity}: the {} window of {} is at its limit; every repository of the identity waits until {}",
        window.kind,
        window.provider,
        crate::log::timestamp(window.reset_ms)
    );
}

fn entry_text(entry: &LiveEntry) -> String {
    match entry {
        LiveEntry::Started { model } => {
            format!("started ({})", model.as_deref().unwrap_or("default model"))
        }
        LiveEntry::Text(text) => text.clone(),
        LiveEntry::Tool { name } => format!("tool: {name}"),
        LiveEntry::Denied { tool } => format!("denied: {tool}"),
        LiveEntry::Error(error) => format!("error: {error}"),
        LiveEntry::Ended { is_error } => {
            if *is_error {
                "ended with an error".to_owned()
            } else {
                "ended".to_owned()
            }
        }
    }
}

/// The prompt of the attempt: the snapshot's prose and verdict, its inlined comments, and the
/// previous attempt's verdict output and refusal from the store (#2: never from the board),
/// and the item's id and `protected` paths for the system prompt.
async fn prompt_of(
    shared: &Shared,
    claimed: &Claimed,
    run: &Run,
    protected: &[String],
) -> prompt::Prompt {
    let reader = &shared.deps.reader;
    let previous = reader
        .verdict_runs(&run.item)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|v| v.attempt < run.attempt)
        .filter_map(|v| v.tail)
        .next_back();
    // Why the daemon refused the previous attempt before its verdict, if it did (#137).
    let refusal = reader
        .attempts(&run.item)
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|a| a.attempt.number + 1 == run.attempt)
        .map_or_default(|a| a.refusal);
    // The background tasks the previous attempt's sessions left running at exit (#201).
    let background_out = reader
        .runs(&run.item)
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.attempt + 1 == run.attempt)
        .map(|r| r.background_out.unwrap_or(0))
        .fold(0, u32::saturating_add);
    let daemon: BTreeSet<String> = reader
        .board_comments(&run.item)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    prompt::build(&prompt::PromptInput {
        item: run.item.to_string(),
        prose: claimed.snapshot.body.clone(),
        verdict: claimed.snapshot.contract.verdict.clone(),
        attempt: run.attempt,
        max_attempts: Rules::default().max_attempts,
        previous_verdict: previous,
        verdict_tail_bytes: prompt::VERDICT_TAIL_BYTES,
        previous_refusal: refusal,
        previous_background_out: background_out,
        standing_instructions: String::new(),
        comments: claimed
            .snapshot
            .comments
            .iter()
            .map(|c| prompt::Comment {
                author: c.author.clone(),
                node_id: String::new(),
                hidden_key: c.key.clone(),
                body: c.body.clone(),
            })
            .collect(),
        daemon_comment_ids: daemon,
        conflict: conflict_of(shared, run).await,
        protected: protected.to_vec(),
        // The sessions offered the `commit` tool commit through it (#299).
        commits_through_tool: commits_through_tool(shared, &claimed.asked.provider),
    })
}

/// Whether the sessions of `provider` commit through the `commit` tool (#299): their
/// `bosun-mcp` offers it, their prompt says so, and a landing conflict of theirs goes to Needs
/// you rather than to a conflict session they could not finish ([`super::landing`]).
pub(crate) fn commits_through_tool(shared: &Shared, provider: &str) -> bool {
    shared.options.commit_tool.contains(provider)
}

/// The `conflict` note of the item as it was stored at landing (#8).
#[derive(serde::Deserialize)]
struct ConflictNote {
    target: String,
    target_head: String,
    files: Vec<String>,
    at_ms: i64,
}

/// The rebase conflict the session `run` was started for (#8, "Landing"): the item's
/// `conflict` note when it is newer than the start of the item's latest earlier session, so
/// for the one session the machine starts in answer to it and for no later one. Only landing
/// in worktree mode (E19) writes the note. A note that does not read is ignored and reported.
async fn conflict_of(shared: &Shared, run: &Run) -> Option<prompt::Conflict> {
    if bosun_mutant::mutant!("mutant_loop_conflict_note_unread") {
        // Mutant (`mutant_loop_conflict_note_unread`): the note is never passed on.
        return None;
    }
    let reader = &shared.deps.reader;
    let body = match reader
        .item_note(&run.item, super::landing::NOTE_CONFLICT)
        .await
    {
        Ok(body) => body?,
        Err(e) => {
            shared.trouble(format!("the conflict note of {}: {e}", run.item));
            return None;
        }
    };
    let note: ConflictNote = match serde_json::from_str(&body) {
        Ok(note) => note,
        Err(e) => {
            shared.trouble(format!(
                "the conflict note of {} is ignored, it does not read: {e}",
                run.item
            ));
            return None;
        }
    };
    let latest = match reader.runs(&run.item).await {
        Ok(runs) => runs
            .iter()
            .filter(|r| (r.attempt, r.spawn) != (run.attempt, run.spawn))
            .map(|r| r.started_ms)
            .max()?,
        Err(e) => {
            shared.trouble(format!("the sessions of {}: {e}", run.item));
            return None;
        }
    };
    (note.at_ms > latest).then_some(prompt::Conflict {
        target: note.target,
        onto: note.target_head,
        files: note.files,
    })
}

/// The variable of the `bosun` MCP server that carries the session's credential (#63).
pub(crate) const CREDENTIAL_VAR: &str = "BOSUN_AGENT_CREDENTIAL";

/// The per-session MCP configuration: `bosun` and the repository's servers (#7). The `bosun`
/// server gets the session's credential in its environment, and the endpoint to call
/// `agent.hello` on (#64); with `--commit-tool` when `commit_tool` (#299).
fn mcp_file(
    shared: &Shared,
    repo: &Repo,
    item: &ItemId,
    id: &SessionId,
    credential: &str,
    commit_tool: bool,
) -> Result<String, String> {
    let mut args = vec![
        "--item".to_owned(),
        item.0.clone(),
        "--session".to_owned(),
        id.as_str().to_owned(),
        "--endpoint".to_owned(),
        shared.options.endpoint.to_string(),
    ];
    // The fourth tool, for a session whose agent cannot commit itself (#299).
    if commit_tool {
        args.push("--commit-tool".to_owned());
    }
    let bosun = serde_json::json!({
        "command": shared.options.mcp,
        "args": args,
        "env": { CREDENTIAL_VAR: credential },
    })
    .to_string();
    let servers: Vec<McpServer> = repo
        .mcp_servers
        .iter()
        .map(|(name, server)| McpServer {
            name: name.clone(),
            config: serde_json::json!({
                "command": server.command,
                "args": server.args,
                "env": server.env,
            })
            .to_string(),
        })
        .collect();
    mcp_config(&bosun, &servers).map_err(|e| e.to_string())
}

/// The session's directory under the daemon's work directory, removed with what it holds when
/// dropped: at the end of the session and on every early return.
struct SessionDir(PathBuf);

impl SessionDir {
    fn create(path: PathBuf) -> std::io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }

    /// Forgets the directory: it is left, with what it holds, for the next daemon (E22).
    fn keep(mut self) {
        self.0 = PathBuf::new();
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            return;
        }
        if let Err(e) = std::fs::remove_dir_all(&self.0)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            crate::log::log!("bosund: removing {}: {e}", self.0.display());
        }
    }
}

/// Where the standard output of session `session` is kept while it runs: what crash recovery
/// classifies a session lost with the daemon from (#68). Outside the session's directory, which
/// holds its credential.
pub(crate) fn tail_path(work_dir: &Path, session: &str) -> PathBuf {
    work_dir.join("tails").join(format!("{session}.jsonl"))
}

/// The session's output as it arrives, on disk, removed when the session task ends; a daemon
/// that dies leaves it for the next start to read.
struct TailFile {
    path: PathBuf,
    file: std::sync::Mutex<Option<std::fs::File>>,
}

impl TailFile {
    /// Opens the file; one that cannot be opened is reported and nothing is kept.
    fn open(path: PathBuf) -> Self {
        let file = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::File::create(&path));
        let file = match file {
            Ok(file) => Some(file),
            Err(e) => {
                crate::log::log!("bosund: {}: {e}", path.display());
                None
            }
        };
        Self {
            path,
            file: std::sync::Mutex::new(file),
        }
    }

    /// Opens the file a previous daemon left for a session this one re-attached (#8): what it
    /// holds is returned, and the session's output from here on is appended to it.
    fn reopen(path: PathBuf) -> (Self, String) {
        let kept = std::fs::read_to_string(&path).unwrap_or_default();
        let file = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
            });
        let file = match file {
            Ok(file) => Some(file),
            Err(e) => {
                crate::log::log!("bosund: {}: {e}", path.display());
                None
            }
        };
        let tail = Self {
            path,
            file: std::sync::Mutex::new(file),
        };
        (tail, kept)
    }

    /// Closes the file and leaves it, as a daemon that dies does: the next daemon reads it
    /// (E22).
    fn keep(mut self) {
        drop(
            self.file
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        self.path = PathBuf::new();
    }

    fn push(&self, line: &str) {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(f) = file.as_mut()
            && writeln!(f, "{line}").is_err()
        {
            *file = None;
        }
    }
}

impl Drop for TailFile {
    fn drop(&mut self) {
        drop(
            self.file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        if self.path.as_os_str().is_empty() {
            return;
        }
        if let Err(e) = std::fs::remove_file(&self.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            crate::log::log!("bosund: removing {}: {e}", self.path.display());
        }
    }
}

/// Writes a new file that only the current user can read: an owner-only DACL on Windows, mode
/// 0600 on Unix. A file left at `path` is replaced.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    #[cfg(windows)]
    let mut file = bosun_proc::pipe::OwnerOnly::new()?.create_file(path)?;
    #[cfg(not(windows))]
    let mut file = {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)?
    };
    file.write_all(bytes)?;
    file.flush()
}

/// What the sessions of a claim ask for (#9): resolved once at claim and
/// stored with the claim's snapshot row, so every attempt and session of the claim, a resume
/// after a daemon restart included, asks for the same model and effort, under the same
/// provider (#299).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    /// The provider whose runner spawns the sessions and whose account limits hold the card.
    pub(crate) provider: String,
    /// The preset the sessions run with; `None` when none applies.
    pub(crate) preset: Option<String>,
    /// The card's first preset, recorded when the claim chose a fallback.
    pub(crate) first: Option<String>,
    /// The model (`--model`).
    pub(crate) model: Option<String>,
    /// The effort level (`--effort`); `None`: no flag is passed.
    pub(crate) effort: Option<String>,
}

impl Asked {
    pub(super) fn from_candidate(
        candidate: bosun_config::settings::Candidate,
        first: Option<String>,
    ) -> Self {
        Self {
            provider: candidate.provider,
            preset: candidate.preset,
            first,
            model: candidate.model,
            effort: candidate.effort,
        }
    }
}

/// What the first candidate asks for, using [the card settings][bosun_config::settings].
pub(crate) fn session_asked(
    contract: &bosun_queue::Contract,
    labels: &[String],
    place: Place<'_>,
) -> Asked {
    let first = settings_of(contract, labels, place)
        .candidates
        .into_iter()
        .next()
        .expect("settings have a first candidate");
    Asked::from_candidate(first, None)
}

pub(crate) fn settings_place<'a>(
    repo_name: &'a str,
    repo: &'a Repo,
    presets: &'a BTreeMap<String, Preset>,
    budget: &'a Budget,
) -> Place<'a> {
    Place {
        repo_name,
        repo,
        identity_name: &repo.identity,
        presets,
        budget,
    }
}

/// Resolves a contract. Two matching preset labels (refused at lint) count as none.
pub(super) fn settings_of(
    contract: &bosun_queue::Contract,
    labels: &[String],
    place: Place<'_>,
) -> Settings {
    let names: BTreeSet<String> = place.presets.keys().cloned().collect();
    let card = CardKeys {
        preset_label: bosun_queue::preset_label(labels, &names).ok().flatten(),
        runner: contract.runner.as_deref(),
        model: contract.model.as_deref(),
        effort: contract.effort.as_deref(),
        verdict_timeout: contract.verdict_timeout,
        budget_eqv: contract.budget.eqv,
        budget_wall: contract.budget.wall,
    };
    resolve(&place, &card)
}

/// Resolves old snapshots and settings independent of presets.
pub(super) fn unlabelled_settings(
    contract: &bosun_queue::Contract,
    repo_name: &str,
    repo: &Repo,
    config: &Config,
) -> Settings {
    let presets = BTreeMap::new();
    settings_of(
        contract,
        &[],
        settings_place(repo_name, repo, &presets, &config.budget),
    )
}

/// Reads the live budget for an in-flight item, including during repository removal.
pub(super) fn claimed_settings(claimed: &Claimed, repo_name: &str, config: &Config) -> Settings {
    let repo = config
        .repos
        .get(repo_name)
        .unwrap_or(&claimed.repo_at_claim);
    unlabelled_settings(&claimed.snapshot.contract, repo_name, repo, config)
}

/// The paths a session may not edit (#7): the policy's protected entries less the card's
/// `allow-protected`. They become the runner's `Edit(...)` deny rules and the system prompt's
/// list. An entry is left out when it and an allowance overlap: for an entry with a `/`, when
/// either covers the other (the path itself or anything under it); for a bare name, when the
/// allowance is a path the name protects (a segment equal to it), or one that may hold such a
/// path: an allowance that is not an existing regular file of the working tree (`is_file`, on
/// the repository-relative path), a directory or a path that does not exist yet. ASCII case is
/// ignored, as in the policy.
///
/// The guard (`bosun_git::protect::protected`) lets a card edit every path an allowance covers,
/// `web/.gitignore` under `allow-protected = ["web"]` included; the runner's deny rules win over
/// its allow rules, so a bare entry's `Edit(...)` rule cannot be carved out under the directory
/// and is left out instead. Leaving an entry out only loses the live refusal: the guard before
/// the verdict still judges every path the commits touched.
pub(crate) fn editable_protection(
    protected: &BTreeSet<String>,
    allowed: &[String],
    is_file: impl Fn(&str) -> bool,
) -> Vec<String> {
    if bosun_mutant::mutant!("mutant_loop_protected_ignores_allowance") {
        // Mutant (`mutant_loop_protected_ignores_allowance`): the card's allowance is ignored.
        return protected.iter().cloned().collect();
    }
    protected
        .iter()
        .filter(|entry| {
            !allowed.iter().any(|allowance| {
                let allowance = normal(allowance);
                if entry.contains('/') {
                    covers(&allowance, entry) || covers(entry, &allowance)
                } else {
                    allowance
                        .split('/')
                        .any(|segment| segment.eq_ignore_ascii_case(entry))
                        // Mutant (`mutant_loop_bare_name_ignores_directory_allowance`): only a
                        // segment equal to the name lifts it.
                        || (!bosun_mutant::mutant!("mutant_loop_bare_name_ignores_directory_allowance")
                            && !is_file(&allowance))
                }
            })
        })
        .cloned()
        .collect()
}

/// A repository-relative path without a leading `./` or a trailing `/`.
fn normal(path: &str) -> String {
    path.trim_start_matches("./")
        .trim_end_matches('/')
        .to_owned()
}

/// Whether `entry` covers `path`: the path itself or anything under it, ASCII case ignored (as
/// `bosun_git`'s allowance check).
fn covers(entry: &str, path: &str) -> bool {
    let entry = normal(entry).to_ascii_lowercase();
    let path = normal(path).to_ascii_lowercase();
    !entry.is_empty()
        && (path == entry
            || path
                .strip_prefix(&entry)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// Where the session's MCP configuration goes: its directory, outside the working tree.
fn mcp_path(dir: &Path, repo: &Repo) -> PathBuf {
    if bosun_mutant::mutant!("mutant_mcp_config_in_tree") {
        // Mutant: the configuration, credential and all, lands in the working tree.
        return repo.path.join(".bosun-mcp.json");
    }
    dir.join("mcp.json")
}

/// How a session whose agent could not be started ended, for the fast-death breaker (#7): a
/// crash by itself that lived no time at all.
fn unstarted() -> Option<SessionEnd> {
    if bosun_mutant::mutant!("mutant_breaker_blind_to_spawn_failure") {
        // Mutant (`mutant_breaker_blind_to_spawn_failure`): the breaker never sees it.
        return None;
    }
    Some(SessionEnd {
        crashed: true,
        by_itself: true,
        lived: Duration::ZERO,
        command_guard: None,
    })
}

/// How a session refused before its spawn ended (a refused lease, an identity refusal): with
/// `event`, and no end for the fast-death breaker, as the agent never ran (#7).
fn refused(event: Event) -> (Event, Option<SessionEnd>) {
    (event, None)
}

/// The session a resume continues: the attempt's last run.
async fn resumed_run(shared: &Shared, run: &Run) -> Option<RunRow> {
    let runs = shared.deps.reader.runs(&run.item).await.ok()?;
    runs.into_iter().rev().find(|r| r.attempt == run.attempt)
}

/// The ids a resumed session continues (#299): bosun's (`.0`, the last run's `session_key`,
/// which keeps naming its directory, credential, tail and trailer) and the provider's (`.1`, the
/// one [`Runner::resume_command`] names): bosun's too for a runner that assigns, else the last
/// run's `provider_session`. `None`: there is nothing to resume by (a runner that does not
/// assign, whose last session never reported an id).
fn resumed_ids(last: Option<&RunRow>, assigns: bool, run: &Run) -> Option<(SessionId, SessionId)> {
    let bosun = last
        .and_then(|last| SessionId::parse(&last.session_key).ok())
        .unwrap_or_else(|| new_session_id(run));
    if assigns {
        return Some((bosun.clone(), bosun));
    }
    let provider = last?
        .provider_session
        .as_deref()
        .and_then(|id| SessionId::parse(id).ok())?;
    Some((bosun, provider))
}

/// Runs one session to its end and records it. Returns the machine's event: its exit as the
/// runner classified it, `identity_refused` when the identity checks refused (#2, #99),
/// `crash` when it could not be started, and `resume_failed` when a resume crashed before the
/// session came up (the CLI found no conversation to resume, #66): the machine then resets the
/// tree to the last commit and starts a fresh session, uncounted.
///
/// The session's git carries the trailer hooks of #59: every commit it makes gets `Item:`,
/// `Run:` and `Session:` with the attempt's values.
#[allow(clippy::too_many_lines)]
pub(crate) async fn session(
    shared: &Arc<Shared>,
    config: &Config,
    claimed: &Claimed,
    run: &Run,
    mut kill: watch::Receiver<Signal>,
    on_blocking: Box<dyn Fn() + Send + Sync>,
) -> Ended {
    // An early return that is not the agent's: the breaker does not observe it (#7). These are
    // a kill (a withdrawn lease request, a setup killed after a reset), a repository or an
    // identity the configuration no longer has, and what the daemon could not prepare (the
    // reset, the credential, the session files, the environment, the run row, the shim's row,
    // the shim's copy and directory: [`Unspawned::Prepare`]). A refused lease and an identity
    // refusal ([`refused`]) and a failed setup return events of their own, also unobserved.
    let crash = Some((run.exited(Exit::Crash), None));
    // The agent's own fast death: its CLI is missing or cannot be started
    // ([`Unspawned::Spawn`]). The breaker counts it (#7), or a repository whose agent is broken
    // would crash every attempt unpaused.
    let unstarted = Some((run.exited(Exit::Crash), unstarted()));
    let Some((repo, identity)) = lookup(config, &shared.options.repo) else {
        return crash;
    };
    // The runner and the program of the claim's provider (#299), the spawn's and the resume's.
    // Mutant (`mutant_loop_runner_of_default`): every session runs the default provider's
    // runner and program, whatever the claim's provider.
    let provider = if bosun_mutant::mutant!("mutant_loop_runner_of_default") {
        super::provider::DEFAULT_PROVIDER
    } else {
        claimed.asked.provider.as_str()
    };
    let runner = match super::provider::agent_of(
        &shared.options,
        provider,
        identity.codex_home.as_deref(),
    ) {
        Ok(found) => found,
        Err(None) => {
            shared.trouble(format!("the agent CLI `{provider}` was not found on PATH"));
            return unstarted;
        }
        // Refused before the claim; a stored claim of a provider this daemon has no runner for.
        Err(Some(reason)) => {
            shared.trouble(format!("{}: {reason}", run.item));
            return crash;
        }
    };
    // Its leases (#8), before its first session: the loop stays responsive meanwhile, and a
    // kill withdraws the request. A later session holds them already and goes on at once, but
    // one after a park takes them again, all or nothing (E24).
    // Mutant (`mutant_loop_skip_leases`): the session starts without waiting for its lease.
    if !bosun_mutant::mutant!("mutant_loop_skip_leases") {
        match super::hold_leases(shared, repo, claimed, &run.item, &mut kill).await {
            Ok(()) => {}
            Err(None) => return crash,
            // A refusal is the configuration's change since the daemon started (E24).
            Err(Some(e)) => {
                shared.trouble(format!("{}: its leases: {e}", run.item));
                // Mutant (`mutant_breaker_counts_a_refused_lease`): the refusal returns as an
                // agent that could not be started, which the breaker counts.
                if bosun_mutant::mutant!("mutant_breaker_counts_a_refused_lease") {
                    return unstarted;
                }
                return Some(refused(Event::ConfigChanged));
            }
        }
    }
    // Fail closed before spawn (#2, rule 2): a refusal here is Needs you as `identity`, with
    // the refusal logged (#99).
    let bundle = {
        let _t = shared
            .deps
            .timings
            .span(&run.item, run.attempt, Step::Identity);
        let (repo, name, identity) = (repo.path.clone(), repo.identity.clone(), identity.clone());
        let shared = shared.clone();
        blocking(move || {
            let bundle = identity::bundle(&name, &identity, &repo)?;
            identity::check(&bundle, &repo, shared.deps.logins.as_ref())?;
            Ok::<_, String>(bundle)
        })
        .await
    };
    let bundle = match bundle {
        Ok(bundle) => bundle,
        Err(e) => {
            shared.trouble(format!("{}: {e}", run.item));
            return Some(refused(Event::IdentityRefused {
                attempt: run.attempt,
                spawn: run.spawn,
            }));
        }
    };

    // C4-C11 of #255: everything up to the spawn.
    let prepare = shared
        .deps
        .timings
        .span(&run.item, run.attempt, Step::SessionPrepare);
    // bosun's id, and for a resume the provider's id it continues (#299).
    let assigns = runner.assigns_session_id();
    let (session_id, resumed, resume_note) = match run.mode {
        SpawnMode::Resume => {
            let last = resumed_run(shared, run).await;
            let Some((id, provider)) = resumed_ids(last.as_ref(), assigns, run) else {
                // Not a resume: the tree is reset and a fresh session starts, uncounted, as
                // after a resume that failed. Nothing was spawned.
                crate::log::log!(
                    "bosund: {}: the last session never reported its provider's id; a fresh \
                     session follows instead of a resume",
                    run.item
                );
                let event = Event::ResumeFailed {
                    attempt: run.attempt,
                    spawn: run.spawn,
                };
                return Some((event, None));
            };
            (id, Some(provider), last.and_then(|last| last.resume_note))
        }
        SpawnMode::Fresh | SpawnMode::Reset => (new_session_id(run), None, None),
    };
    // Where the item's files are: its worktree in worktree mode (#8).
    let git_repo = Git::new(&claimed.workdir);
    if run.mode == SpawnMode::Reset {
        let git_repo = git_repo.clone();
        let reset = blocking(move || {
            let head = git::head(&git_repo)?;
            git::reset_to(&git_repo, &head)
        })
        .await;
        if let Err(e) = reset {
            shared.trouble(format!(
                "{}: the reset before a fresh session: {e}",
                run.item
            ));
            return crash;
        }
        // Worktree mode (#8): the reset took what `setup` made with it; it is made again
        // before the session starts. A failure is Needs you, not the session.
        // Mutant (`mutant_loop_reset_without_setup`): the session starts without it.
        if let Some(wt) = &claimed.worktree
            && !bosun_mutant::mutant!("mutant_loop_reset_without_setup")
        {
            match wt
                .workspace
                .setup(
                    shared,
                    identity,
                    (&run.item, run.attempt),
                    &wt.worktree,
                    &mut kill,
                )
                .await
            {
                Ok(()) => {}
                Err(super::workspace::Unopened::Killed) => return crash,
                Err(super::workspace::Unopened::Setup(failed)) => {
                    shared.trouble(format!(
                        "{}: the setup after the reset before a fresh session failed: {failed}",
                        run.item
                    ));
                    super::outbox::note_setup(shared, &run.item, &failed.cause(), &failed.tail)
                        .await;
                    return Some((Event::SetupFailed, None));
                }
                Err(super::workspace::Unopened::Error(e)) => {
                    shared.trouble(format!(
                        "{}: the setup after the reset before a fresh session: {e}",
                        run.item
                    ));
                    super::outbox::note_setup(shared, &run.item, &e.to_string(), "").await;
                    return Some((Event::SetupFailed, None));
                }
            }
        }
    }

    // The session's credential (#63), revoked when `credential` is dropped: when the process
    // is gone, or on any early return.
    let commit_env = CommitEnv::default();
    let credential = shared.deps.credentials.issue(binding(
        shared,
        repo,
        claimed,
        run,
        &session_id,
        commit_env.clone(),
        on_blocking,
    ));
    let credential = match credential {
        Ok(credential) => credential,
        Err(e) => {
            shared.trouble(format!("{}: the session's credential: {e}", run.item));
            return crash;
        }
    };

    let protected = editable_protection(
        &repo.policy.protected,
        &claimed.snapshot.contract.allow_protected,
        |allowance| repo.path.join(allowance).is_file(),
    );
    let prompt = prompt_of(shared, claimed, run, &protected).await;
    let dir = shared
        .options
        .work_dir
        .join("sessions")
        .join(session_id.as_str());
    let files = (|| -> Result<(SessionDir, PathBuf, PathBuf, PathBuf, Hooks), String> {
        let dir = SessionDir::create(dir).map_err(|e| e.to_string())?;
        let system = dir.0.join("system.md");
        std::fs::write(&system, &prompt.system).map_err(|e| e.to_string())?;
        // The compaction instructions, printed by the PreCompact hook of the settings (#7).
        let compact = dir.0.join("compact.md");
        std::fs::write(&compact, &prompt.compaction).map_err(|e| e.to_string())?;
        let settings = dir.0.join("settings.json");
        let text = session_settings(&compact).map_err(|e| e.to_string())?;
        std::fs::write(&settings, text).map_err(|e| format!("{}: {e}", settings.display()))?;
        let mcp = mcp_path(&dir.0, repo);
        write_private(
            &mcp,
            mcp_file(
                shared,
                repo,
                &run.item,
                &session_id,
                credential.token(),
                commits_through_tool(shared, &claimed.asked.provider),
            )?
            .as_bytes(),
        )
        .map_err(|e| format!("{}: {e}", mcp.display()))?;
        let hooks = Hooks::install(dir.0.join("git-hooks"))
            .map_err(|e| format!("the trailer hooks: {e}"))?;
        Ok((dir, system, mcp, settings, hooks))
    })();
    let (session_dir, system_file, mcp_config_file, settings_file, hooks) = match files {
        Ok(files) => files,
        Err(e) => {
            shared.trouble(format!("{}: the session files: {e}", run.item));
            return crash;
        }
    };
    // Mutant (`mutant_loop_session_in_user_checkout`): in worktree mode the session runs in the
    // user's checkout.
    let cwd = if bosun_mutant::mutant!("mutant_loop_session_in_user_checkout") {
        repo.path.clone()
    } else {
        claimed.workdir.clone()
    };
    let ctx = SessionContext {
        cwd,
        writable_dirs: workspace::writable_dirs(repo),
        session_id: session_id.clone(),
        prompt: prompt.user,
        resume_note,
        system_prompt_file: system_file,
        mcp_config_file,
        settings_file,
        repo_mcp_servers: repo.mcp_servers.keys().cloned().collect(),
        policy: ToolPolicy {
            allow_push: repo.policy.push,
            // The operator token's file (#67).
            deny: shared.deps.control.deny_rules(),
            protected,
            ..ToolPolicy::default()
        },
        model: claimed.asked.model.clone(),
        effort: claimed.asked.effort.clone(),
    };
    for dir in &ctx.writable_dirs {
        if let Err(e) = std::fs::create_dir_all(dir) {
            shared.trouble(format!(
                "{}: the writable directory {}: {e}",
                run.item,
                dir.display()
            ));
            return crash;
        }
    }
    #[cfg(test)]
    if let Some(before) = shared.options.before_agent_command {
        before(&ctx.system_prompt_file);
    }
    let command = match &resumed {
        Some(provider_id) => runner.resume_command(provider_id, &ctx),
        None => runner.command(&ctx),
    };
    let mut env = match identity::agent_env(&bundle, &shared.options.work_dir) {
        Ok(env) => env,
        Err(e) => {
            shared.trouble(format!("{}: the agent environment: {e}", run.item));
            return crash;
        }
    };
    // The trailer hooks of #59 (D6 of #7), in the session's directory: only this session's git
    // reaches them, through command-scope configuration after the identity's own entries.
    env.add_git_config(hooks.git_config());
    let trailers = Trailers {
        item: run.item.0.clone(),
        run: git::run_label(run.attempt, run.spawn),
        session: session_id.to_string(),
    };
    // The checkout as git spells its top level, which the hook compares with its own: a
    // commit the agent makes in another repository gets no trailer (#134). Its own hooks
    // directory, from the same git, spares each hook the lookup when it has no own hook (#270).
    let located = {
        let git_repo = git_repo.clone();
        let hooks = hooks.clone();
        let agent_env: Vec<(OsString, OsString)> =
            env.iter().map(|(k, v)| (k.into(), v.to_owned())).collect();
        match blocking(move || hooks.locate(&git_repo, agent_env)).await {
            Ok(located) => located,
            Err(e) => {
                shared.trouble(format!("{}: the checkout's top level: {e}", run.item));
                return crash;
            }
        }
    };
    for (name, value) in located.env(&trailers) {
        env.add_session_var(&name, value);
    }
    // What the session's own git runs under: the daemon's commit for it does too (#299).
    let _ = commit_env.set(env.iter().map(|(k, v)| (k.into(), v.to_owned())).collect());
    let mut vars: Vec<(OsString, OsString)> =
        env.iter().map(|(k, v)| (k.into(), v.to_owned())).collect();
    vars.extend(command.env.iter().cloned());
    // The shared build directory (E1), and the worktree's files made newer than its last build.
    if let Err(e) = workspace::shared_build(repo, &command.cwd, &mut vars, true).await {
        shared.trouble(format!("{}: {e}", run.item));
        return crash;
    }

    let start_head = {
        let git_repo = git_repo.clone();
        blocking(move || git::head(&git_repo)).await.ok()
    };
    // The run row before the spawn: a transcript of this id is a run session (#57).
    let start = Write::Run(RunStart {
        item: run.item.clone(),
        attempt: run.attempt,
        spawn: run.spawn,
        mode: run.mode,
        provider: claimed.asked.provider.clone(),
        session_key: session_id.to_string(),
        started_ms: now_ms(),
        start_sha: start_head.clone(),
        effort: ctx.effort.clone(),
        preset: claimed.asked.preset.clone(),
    });
    let mut writes = vec![start];
    // A resume of a runner that does not assign continues the provider's session it names: the
    // run is bound to it from the start, so a resume of this run names it too (#299).
    let bound = resumed.filter(|_| !assigns);
    if let Some(provider_id) = &bound {
        writes.push(Write::RunProviderSession {
            item: run.item.clone(),
            attempt: run.attempt,
            spawn: run.spawn,
            provider_session: provider_id.to_string(),
        });
    }
    if let Err(e) = shared.deps.writer.write(writes).await {
        shared.trouble(format!("{}: the run cannot be recorded: {e}", run.item));
        return crash;
    }

    let spec = ChildSpec {
        program: command.program.clone(),
        args: command.args.clone(),
        env: vars,
        cwd: command.cwd.clone(),
        stdin: command.stdin.clone().map(String::into_bytes),
    };
    let guard = Guard::prepare(
        repo,
        claimed,
        &runner,
        &session_dir.0,
        (&spec.cwd, &spec.env),
        run,
    )
    .await;
    let tail_file = TailFile::open(tail_path(&shared.options.work_dir, session_id.as_str()));
    // Worktree mode (E19): the agent runs under the session shim.
    // Mutant (`mutant_loop_sessions_without_shim`): it is a plain child of the daemon.
    let shim_dir = (claimed.worktree.is_some()
        && !bosun_mutant::mutant!("mutant_loop_sessions_without_shim"))
    .then(|| session_dir.0.join(format!("shim-s{}", run.spawn)));
    // The shim's row before the spawn: a daemon that dies right after it leaves a row that
    // names the session's record, which recovery follows or reaps.
    // Mutant (`mutant_loop_process_row_after_spawn`): the row is written after the spawn.
    if let Some(dir) = &shim_dir
        && !bosun_mutant::mutant!("mutant_loop_process_row_after_spawn")
    {
        let write = Write::Process(new_process(run, &session_id, &credential, dir, None));
        if let Err(e) = shared.deps.writer.write(vec![write]).await {
            let reason = format!("the session's shim: {e}");
            shared.trouble(format!("{}: {reason}", run.item));
            end(
                shared,
                run,
                Exit::Crash,
                start_head.as_deref(),
                &git_repo,
                &[],
                Some(0),
                None,
                Some(reason),
                None,
            )
            .await;
            return crash;
        }
    }
    let spawning = Instant::now();
    drop(prepare);
    // A command its runner refused while building it (#311: Codex's unreadable system prompt)
    // starts nothing, not even the shim: the session ends as a crash with the refusal.
    // Mutant (`mutant_session_codex_refusal_spawns`): the daemon ignores the refusal.
    let refusal = command
        .refusal
        .as_ref()
        .filter(|_| !bosun_mutant::mutant!("mutant_session_codex_refusal_spawns"));
    let spawned = match (refusal, &shim_dir) {
        (Some(refusal), _) => Err(Unspawned::Spawn(refusal.clone())),
        (None, Some(dir)) => spawn_under_shim(shared, run, &spec, dir).await,
        (None, None) => shared
            .deps
            .spawner
            .spawn(&spec)
            .map_err(|e| Unspawned::Spawn(e.to_string())),
    };
    let spawned = match spawned {
        Ok(spawned) => spawned,
        Err(unspawned) => {
            let e = unspawned.message();
            let reason = format!("{} cannot be started: {e}", command.program.display());
            shared.trouble(format!("{}: {reason}", run.item));
            if let Some(dir) = &shim_dir {
                process_gone(shared, run, &session_record(dir)).await;
            }
            end(
                shared,
                run,
                Exit::Crash,
                start_head.as_deref(),
                &git_repo,
                &[],
                Some(0),
                None,
                Some(reason),
                None,
            )
            .await;
            return Some((run.exited(Exit::Crash), unspawned.session_end()));
        }
    };
    // The fast-death breaker measures a session from here (#7).
    let spawned_at = Instant::now();
    let key = spawned.tree.key();
    set_child(&run.child, Some(key));
    let shim_run = match &shim_dir {
        Some(dir) => record_shim(shared, run, &session_id, &credential, dir).await,
        None => None,
    };
    record_child(shared, run, key).await;
    shared.publish(EventBody::SessionStarted {
        item: run.item.to_string(),
        attempt: run.attempt,
        spawn: run.spawn,
        mode: mode_name(run.mode).to_owned(),
        session: Some(session_id.to_string()),
    });
    let following = Following {
        runner,
        guard,
        session_id,
        credential: Some(credential),
        session_dir,
        under_shim: shim_dir.is_some(),
        shim_run,
        tail_file,
        tail: Tail::default(),
        background: BackgroundTasks::default(),
        up: false,
        start_head,
        git_repo,
        await_hello: true,
        consumed: (0, 0),
        spawned_at: Some(spawned_at),
        spawning,
        identity: repo.identity.clone(),
        provider: claimed.asked.provider.clone(),
        bound: ProviderBinding::new(assigns, bound),
    };
    follow(shared, run, following, spawned, kill).await
}

/// The provider's own id of a session whose runner does not assign one (#299): the id the
/// session is bound to (stored on its run row, or about to be), and another id it reported
/// since, which refuses it: one session, one provider session, never re-bound.
#[derive(Debug, Default)]
struct ProviderBinding {
    /// The runner takes bosun's id: nothing to bind (its reports are only checked and logged).
    assigns: bool,
    /// The provider's id the session is bound to.
    id: Option<SessionId>,
    /// `id` is on the run row.
    stored: bool,
    /// Another id than `id` that the session reported.
    other: Option<SessionId>,
}

impl ProviderBinding {
    /// A binding for a runner that assigns ids (`assigns`) or does not, bound to `stored`, an
    /// id already on the run row (a resume's, a re-attached session's).
    fn new(assigns: bool, stored: Option<SessionId>) -> Self {
        Self {
            assigns,
            stored: stored.is_some(),
            id: stored,
            other: None,
        }
    }

    /// The session reported `reported`: the first id binds it; the same id again is nothing;
    /// another is kept as the refusal's.
    fn report(&mut self, reported: SessionId) {
        if self.assigns || self.other.is_some() {
            return;
        }
        match &self.id {
            None => self.id = Some(reported),
            Some(id) if *id == reported => {}
            // Mutant (`mutant_loop_resume_other_thread`): another id is accepted, the session
            // goes on bound to the first.
            Some(_) if bosun_mutant::mutant!("mutant_loop_resume_other_thread") => {}
            Some(_) => self.other = Some(reported),
        }
    }

    /// The id to store on the run row now, once.
    fn unstored(&mut self) -> Option<SessionId> {
        if self.stored || self.id.is_none() {
            return None;
        }
        self.stored = true;
        self.id.clone()
    }

    /// Why the session is refused: it reported `other` while bound to `id`.
    fn refusal(&self, item: &ItemId) -> Option<String> {
        let (Some(id), Some(other)) = (&self.id, &self.other) else {
            return None;
        };
        Some(format!(
            "{item}: the session bound to the provider's session {id} reported another one, \
             {other}; it was killed, never re-bound"
        ))
    }
}

/// Stores the provider's id `binding` holds and has not stored yet on `run`'s row (#299).
async fn store_binding(shared: &Shared, run: &Run, binding: &std::sync::Mutex<ProviderBinding>) {
    let unstored = binding
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unstored();
    let Some(id) = unstored else {
        return;
    };
    // Mutant (`mutant_loop_provider_session_not_stored`): the reported id is never written.
    if bosun_mutant::mutant!("mutant_loop_provider_session_not_stored") {
        return;
    }
    let write = Write::RunProviderSession {
        item: run.item.clone(),
        attempt: run.attempt,
        spawn: run.spawn,
        provider_session: id.to_string(),
    };
    if let Err(e) = shared.deps.writer.write(vec![write]).await {
        shared.trouble(format!(
            "{}: the provider's session id {id} cannot be recorded: {e}",
            run.item
        ));
    }
}

/// Records `key` as the session's child on its attempt, for crash recovery's reaping (#68).
async fn record_child(shared: &Shared, run: &Run, key: bosun_proc::ProcessKey) {
    let child = Write::SessionChild {
        item: run.item.clone(),
        attempt: run.attempt,
        pid: key.pid,
        pid_started_ms: key.start.raw().cast_signed(),
    };
    if let Err(e) = shared.deps.writer.write(vec![child]).await {
        shared.trouble(format!("{}: the session's child: {e}", run.item));
    }
}

/// What following a session to its end needs: of one just spawned, or of one a previous daemon
/// left running under its shim ([`attach`]).
struct Following {
    runner: super::provider::AgentRunner,
    guard: Option<Guard>,
    session_id: SessionId,
    /// The session's credential, revoked when the session's process is gone; `None` when it
    /// could not be re-admitted after a restart.
    credential: Option<crate::agent::Issued>,
    /// Removed once the session (and under the shim, its shim) is gone.
    session_dir: SessionDir,
    under_shim: bool,
    shim_run: Option<ShimRun>,
    tail_file: TailFile,
    /// The session's output read so far, for the exit's classification.
    tail: Tail,
    /// The session's background tasks (#201), counted from every line of its stdout so far.
    background: BackgroundTasks,
    /// The session came up (the CLI's `init` was read).
    up: bool,
    /// HEAD when the session started: the start of its commit range.
    start_head: Option<String>,
    git_repo: Git,
    /// The handshake of #64 is still to come.
    await_hello: bool,
    /// The bytes of each stream consumed so far, in whole lines (E18).
    consumed: (u64, u64),
    /// Right after the spawn returned, for the fast-death breaker (#7); `None` for a session a
    /// previous daemon started ([`attach`]), which never counts toward it.
    spawned_at: Option<Instant>,
    /// When the spawn began, the start of the session's span (#255).
    spawning: Instant,
    /// The identity of the session's repository: a window limit holds its account (#10).
    identity: String,
    /// The claim's provider (#299): the window a limit holds is this provider's.
    provider: String,
    /// The provider's own id of the session, for a runner that does not assign (#299).
    bound: ProviderBinding,
}

/// Follows a running session to its end: reads both streams (the live entries, the tail, the
/// offsets), classifies its exit and records the run's end and its commit range.
#[allow(clippy::too_many_lines)]
async fn follow(
    shared: &Arc<Shared>,
    run: &Run,
    following: Following,
    spawned: bosun_proc::Spawned,
    mut kill: watch::Receiver<Signal>,
) -> Ended {
    let Following {
        runner,
        mut guard,
        session_id,
        credential,
        session_dir,
        under_shim,
        mut shim_run,
        tail_file,
        mut tail,
        mut background,
        up,
        start_head,
        git_repo,
        await_hello,
        mut consumed,
        spawned_at,
        spawning,
        identity,
        provider,
        bound,
    } = following;
    let bound = std::sync::Mutex::new(bound);
    let assigns = runner.assigns_session_id();
    let session_span = shared
        .deps
        .timings
        .span(&run.item, run.attempt, Step::Session)
        .since(spawning);
    let said_hello = |credential: &Option<crate::agent::Issued>| {
        credential
            .as_ref()
            .is_some_and(crate::agent::Issued::said_hello)
    };
    let bosun_proc::Spawned {
        mut tree,
        stdout,
        stderr,
    } = spawned;

    let mut out = BufReader::new(stdout);
    let mut err = BufReader::new(stderr);
    let (mut out_line, mut err_line) = (Vec::new(), Vec::new());
    let (mut out_open, mut err_open) = (true, true);
    let mismatch = std::sync::atomic::AtomicBool::new(false);
    // The session came up (the CLI's `init`): a crash after it is not a failed resume.
    let up = std::sync::atomic::AtomicBool::new(up);
    let on_line =
        |stream: OutputStream, bytes: &[u8], tail: &mut Tail, background: &mut BackgroundTasks| {
            let line = String::from_utf8_lossy(bytes).trim_end().to_owned();
            let texts: Vec<(String, Option<String>)> = match stream {
                OutputStream::Stdout => {
                    let entries = runner.live_entries(&line);
                    if entries
                        .iter()
                        .any(|e| matches!(e, LiveEntry::Started { .. }))
                    {
                        up.store(true, Ordering::Relaxed);
                    }
                    let texts = entries
                        .iter()
                        .map(|e| {
                            let tool = match e {
                                LiveEntry::Tool { name } => Some(name.clone()),
                                _ => None,
                            };
                            (entry_text(e), tool)
                        })
                        .collect();
                    if let Some(reported) = runner.session_id(&line) {
                        if !assigns {
                            // The provider's own id (#299), stored and checked by the loop.
                            bound
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .report(reported);
                        } else if reported != session_id && !mismatch.swap(true, Ordering::Relaxed)
                        {
                            crate::log::log!(
                                "bosund: {}: the session reports id {reported}, not {session_id}",
                                run.item
                            );
                        }
                    }
                    background.observe(runner.background(&line));
                    tail_file.push(&line);
                    tail.push(line);
                    texts
                }
                OutputStream::Stderr => vec![(line, None)],
            };
            for (text, tool) in texts {
                shared.publish(EventBody::SessionOutput {
                    item: run.item.to_string(),
                    attempt: run.attempt,
                    spawn: run.spawn,
                    stream,
                    line: text,
                    tool,
                });
            }
        };
    // The handshake (#64): `bosun-mcp` says hello within the timeout, or the session is killed.
    let handshake = tokio::time::sleep(shared.options.handshake);
    tokio::pin!(handshake);
    let mut awaiting_hello = await_hello && !bosun_mutant::mutant!("mutant_mcp_skip_handshake");
    let mut missed = false;
    // Why the session was killed for reporting another provider's session than its own (#299).
    let mut rebound: Option<String> = None;
    let mut guard_refusal = None;
    let refusal = |bound: &std::sync::Mutex<ProviderBinding>| {
        bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refusal(&run.item)
    };
    // Offsets read just before the output goes quiet are written a second later all the same:
    // a daemon that dies while the agent is silent leaves them in the row (E18).
    let mut flush = tokio::time::interval(OFFSETS_EVERY);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let status = {
        let mut wait = tree.wait();
        loop {
            // The provider's id as soon as it is reported (#299): stored, or refused when it is
            // not the one the session is bound to. Checked first too, for what a re-attached
            // session reported before the restart.
            store_binding(shared, run, &bound).await;
            if let Some(reason) = refusal(&bound) {
                rebound = Some(reason);
                break None;
            }
            tokio::select! {
                _ = flush.tick(), if shim_run.is_some() => {}
                () = &mut handshake, if awaiting_hello => {
                    awaiting_hello = false;
                    if !said_hello(&credential) {
                        missed = true;
                        break None;
                    }
                }
                read = out.read_until(b'\n', &mut out_line), if out_open => {
                    if matches!(read, Ok(0) | Err(_)) {
                        out_open = false;
                    }
                    if !out_line.is_empty() {
                        consumed.0 += whole_line(&out_line);
                        on_line(OutputStream::Stdout, &out_line, &mut tail, &mut background);
                        if let Some(guard) = guard.as_mut() {
                            let killed = tokio::select! {
                                refused = guard.judge(&runner, &out_line, run) => {
                                    guard_refusal = refused;
                                    false
                                }
                                () = killed(&mut kill) => true,
                            };
                            out_line.clear();
                            if killed || guard_refusal.is_some() {
                                break None;
                            }
                        }
                        out_line.clear();
                    }
                }
                read = err.read_until(b'\n', &mut err_line), if err_open => {
                    if matches!(read, Ok(0) | Err(_)) {
                        err_open = false;
                    }
                    if !err_line.is_empty() {
                        consumed.1 += whole_line(&err_line);
                        on_line(OutputStream::Stderr, &err_line, &mut tail, &mut background);
                        err_line.clear();
                    }
                }
                status = &mut wait => break Some(status),
                () = killed(&mut kill) => break None,
            }
            if let Some(shim_run) = shim_run.as_mut() {
                shim_run.offsets(shared, consumed, false).await;
            }
        }
    };
    drop(session_span);
    // The child has exited or is being killed: no wake check may take it for dead now.
    set_child(&run.child, None);
    let lived = spawned_at.map_or(Duration::ZERO, |at| at.elapsed());
    // A graceful stop (E22): a session under its shim is left running for the next daemon,
    // which re-attaches it as it would after a crash. Its tree is not killed and nothing of its
    // end is written: not the run's end, not the row's `gone`, not the lease journal's shim
    // (the item's leases stay held: their holder's shim is alive, E16). Its files stay. Only
    // the offsets read so far are written once more, and its credential goes (the next daemon
    // re-admits it from the row's digest).
    // Mutant (`mutant_loop_stop_kills_shim_sessions`): `Detach` is taken for `Kill`.
    let detached = status.is_none()
        && !missed
        && rebound.is_none()
        && guard_refusal.is_none()
        && *kill.borrow() == Signal::Detach
        && !bosun_mutant::mutant!("mutant_loop_stop_kills_shim_sessions");
    if detached && let Some(shim_run) = shim_run.as_mut() {
        drop((out, err));
        shim_run.offsets(shared, consumed, true).await;
        drop(credential);
        session_dir.keep();
        tail_file.keep();
        crate::log::log!(
            "bosund: {}: the daemon stops; session {session_id} goes on under shim pid {}",
            run.item,
            shim_run.shim.pid
        );
        drop(tree);
        return None;
    }
    // Whatever the session left running in its container goes with it, and so does its
    // credential.
    // A session that ended before the timeout must have said hello too.
    let missed = missed || (awaiting_hello && status.is_some() && !said_hello(&credential));
    let drain = shared
        .deps
        .timings
        .span(&run.item, run.attempt, Step::Drain);
    // Whatever the session left running in its container goes with it, and so do its
    // credential and its files.
    let _ = tree.kill_tree();
    drop(credential);
    // The shim's files and the guard for any remaining stdout stay through the drain.
    let session_dir = if under_shim || guard.is_some() {
        Some(session_dir)
    } else {
        drop(session_dir);
        None
    };
    let deadline = Instant::now() + DRAIN;
    while out_open || err_open {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        tokio::select! {
            read = out.read_until(b'\n', &mut out_line), if out_open => {
                if matches!(read, Ok(0) | Err(_)) {
                    out_open = false;
                }
                if !out_line.is_empty() {
                    consumed.0 += whole_line(&out_line);
                    on_line(OutputStream::Stdout, &out_line, &mut tail, &mut background);
                    if status.is_some() && guard_refusal.is_none()
                        && let Some(guard) = guard.as_mut()
                    {
                        guard_refusal = guard.judge(&runner, &out_line, run).await;
                    }
                    out_line.clear();
                }
            }
            read = err.read_until(b'\n', &mut err_line), if err_open => {
                if matches!(read, Ok(0) | Err(_)) {
                    err_open = false;
                }
                if !err_line.is_empty() {
                    consumed.1 += whole_line(&err_line);
                    on_line(OutputStream::Stderr, &err_line, &mut tail, &mut background);
                    err_line.clear();
                }
            }
            () = tokio::time::sleep(left) => break,
        }
    }
    // The output files are closed before the shim's directory goes.
    drop((out, err));
    // What the last lines reported (#299).
    store_binding(shared, run, &bound).await;
    let rebound = rebound.or_else(|| refusal(&bound));
    let capped = match shim_run.as_mut() {
        Some(shim_run) => {
            shim_run.offsets(shared, consumed, true).await;
            shim_ended(shared, run, shim_run).await
        }
        None => false,
    };
    drop(session_dir);
    drop(drain);
    let ended = status.is_some();
    let guarded = guard_refusal.is_some();
    // How it ended, for the fast-death breaker (#7): a re-attached session outlived a daemon.
    let end_of = |exit: Exit| SessionEnd {
        crashed: exit == Exit::Crash && spawned_at.is_some(),
        by_itself: ended && !missed && !capped && !guarded,
        lived,
        command_guard: None,
    };
    if missed && guard_refusal.is_none() {
        let reason = format!(
            "bosun-mcp ({}) did not say hello within {} s of the spawn; the session was killed",
            shared.options.mcp.display(),
            shared.options.handshake.as_secs()
        );
        shared.trouble(format!("{}: {reason}", run.item));
        let denials = runner.denials(&tail);
        let background_out = background_left(run, &background);
        end(
            shared,
            run,
            Exit::Crash,
            start_head.as_deref(),
            &git_repo,
            &denials,
            background_out,
            None,
            Some(reason),
            None,
        )
        .await;
        shared.publish(EventBody::SessionEnded {
            item: run.item.to_string(),
            attempt: run.attempt,
            spawn: run.spawn,
            exit: events::exit_name(Some(Exit::Crash)).to_owned(),
        });
        let event = Event::NoHandshake {
            attempt: run.attempt,
            spawn: run.spawn,
        };
        return Some((event, Some(end_of(Exit::Crash))));
    }
    // A session that reported another provider's session than the one it is bound to (a
    // resume that continued another thread): killed, and a crash whose reason names both
    // (#299), on the run as its end reason too (#308).
    if let Some(reason) = rebound {
        shared.trouble(reason.clone());
        let denials = runner.denials(&tail);
        let background_out = background_left(run, &background);
        end(
            shared,
            run,
            Exit::Crash,
            start_head.as_deref(),
            &git_repo,
            &denials,
            background_out,
            None,
            Some(reason),
            None,
        )
        .await;
        shared.publish(EventBody::SessionEnded {
            item: run.item.to_string(),
            attempt: run.attempt,
            spawn: run.spawn,
            exit: events::exit_name(Some(Exit::Crash)).to_owned(),
        });
        return Some((run.exited(Exit::Crash), Some(end_of(Exit::Crash))));
    }
    let mut guard_exhausted = false;
    let (exit, published, window, reason) = if let Some(refusal) = &guard_refusal {
        let (exhausted, reason) = refusal.outcome(shared, run).await;
        guard_exhausted = exhausted;
        let exit = if guard_exhausted {
            Exit::Crash
        } else {
            // The same resume path as a busy CLI, with its wake time already due.
            Exit::Limit {
                reset_ms: Some(shared.deps.clock.wall_ms()),
            }
        };
        (exit, guard_exhausted.then_some(exit), None, Some(reason))
    } else {
        match status {
            Some(status) => {
                let code = status.ok().and_then(|s| s.code());
                let classified = runner.classify_exit(ProcessExit { code }, &tail);
                let now = shared.deps.clock.wall_ms();
                let exit = exit_of(&classified, now);
                let window = window_of(&classified, &provider, now);
                if let Some(window) = window.as_ref() {
                    hold_account(shared, &identity, window, now);
                }
                // A crash's reason, as the runner read it from the tail (#308).
                let reason = match classified {
                    bosun_runner::Exit::Crash { reason } => Some(reason),
                    _ => None,
                };
                (exit, Some(exit), window, reason)
            }
            // Killed by the daemon: recorded as a crash; the machine has moved on already.
            None => (Exit::Crash, None, None, None),
        }
    };
    let denials = runner.denials(&tail);
    let background_out = background_left(run, &background);
    end(
        shared,
        run,
        exit,
        start_head.as_deref(),
        &git_repo,
        &denials,
        background_out,
        window,
        reason,
        guard_refusal,
    )
    .await;
    shared.publish(EventBody::SessionEnded {
        item: run.item.to_string(),
        attempt: run.attempt,
        spawn: run.spawn,
        exit: events::exit_name(published).to_owned(),
    });
    if capped && ended && !guarded {
        shared.trouble(format!(
            "{}: the session shim killed the session at the item's wall-clock cap ({} s)",
            run.item,
            run.shim_cap.as_secs()
        ));
        return Some((Event::BudgetExceeded, Some(end_of(exit))));
    }
    if run.mode == SpawnMode::Resume
        && exit == Exit::Crash
        && !guard_exhausted
        && ended
        && !up.load(Ordering::Relaxed)
    {
        crate::log::log!(
            "bosund: {}: the resume of session {session_id} failed; a fresh session follows",
            run.item
        );
        let event = Event::ResumeFailed {
            attempt: run.attempt,
            spawn: run.spawn,
        };
        return Some((event, Some(end_of(exit))));
    }
    let command_guard = guarded.then_some(if guard_exhausted {
        GuardEnd::Exhausted
    } else {
        GuardEnd::Resume
    });
    Some((
        run.exited(exit),
        Some(SessionEnd {
            command_guard,
            ..end_of(exit)
        }),
    ))
}

/// A session a previous daemon left under its shim (#8, E3), as crash recovery found it: its
/// `process` row, its run row, the shim's record and the session re-attached from the row's
/// offsets.
#[derive(Debug)]
pub(crate) struct Attached {
    pub(crate) process: ProcessRow,
    pub(crate) run: RunRow,
    pub(crate) record: Record,
    pub(crate) spawned: bosun_proc::Spawned,
}

/// Follows `attached`, the session of `run` that a previous daemon started under the shim, to
/// its end, as [`session`] follows one it spawned. Everything comes from the store and the
/// disk: the session id from the run row (no new run row, no new id); the credential re-admitted
/// from the row's digest with the session's binding, as having said hello (its `bosun-mcp`
/// said it to the previous daemon), and revoked at the end; the output read so far from the
/// tail file, appended to from here on; the start of the commit range from the run row's start
/// head, else (a row written before it was recorded) the attempt's previous session's end,
/// else the item's base.
///
/// `recovering` is the loop's guard of its recovery (#8, E10): until the credential is
/// re-admitted, with its attempt's call counts read back from the store, an unknown credential
/// is refused as retryable. It is dropped right after, or at any return before.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) async fn attach(
    shared: &Arc<Shared>,
    config: &Config,
    claimed: &Claimed,
    run: &Run,
    attached: Attached,
    mut kill: watch::Receiver<Signal>,
    on_blocking: Box<dyn Fn() + Send + Sync>,
    recovering: Option<Recovering>,
) -> Ended {
    let crash = Some((run.exited(Exit::Crash), None));
    let Some((repo, identity)) = lookup(config, &shared.options.repo) else {
        return crash;
    };
    let Attached {
        process,
        run: run_row,
        record,
        spawned,
    } = attached;
    let Ok(session_id) = SessionId::parse(&run_row.session_key) else {
        shared.trouble(format!(
            "{}: the session id {:?} does not parse",
            run.item, run_row.session_key
        ));
        return crash;
    };
    // Read by the runner of the provider the claim started with (#299).
    let Some(runner) = super::provider::reader_of(
        &shared.options,
        &claimed.asked.provider,
        identity.codex_home.as_deref(),
    ) else {
        shared.trouble(format!(
            "{}: session {session_id} runs under the provider `{}`, which has no runner in this \
             daemon or no `codex_home`",
            run.item, claimed.asked.provider
        ));
        return crash;
    };
    // The leases it holds already: granted again at once (E16).
    if !bosun_mutant::mutant!("mutant_loop_skip_leases") {
        match super::hold_leases(shared, repo, claimed, &run.item, &mut kill).await {
            Ok(()) => {}
            Err(None) => return crash,
            // A refusal is the configuration's change since the daemon started (E24).
            Err(Some(e)) => {
                shared.trouble(format!("{}: its leases: {e}", run.item));
                return Some(refused(Event::ConfigChanged));
            }
        }
    }
    let digest = process
        .credential_digest
        .as_deref()
        .and_then(|d| <[u8; 32]>::try_from(d).ok());
    if digest.is_some() {
        restore_calls(shared, run).await;
    }
    let credential = if bosun_mutant::mutant!("mutant_loop_reattach_without_credential") {
        // Mutant (`mutant_loop_reattach_without_credential`): the stored digest is not
        // re-admitted; the session's agent calls are refused.
        None
    } else {
        let commit_env = if digest.is_some() && commits_through_tool(shared, &run_row.provider) {
            restored_commit_env(shared, repo, identity, claimed, run, &session_id).await
        } else {
            CommitEnv::default()
        };
        digest.map(|digest| {
            shared.deps.credentials.readmit(
                digest,
                binding(
                    shared,
                    repo,
                    claimed,
                    run,
                    &session_id,
                    commit_env,
                    on_blocking,
                ),
            )
        })
    };
    // The loop's recovery has re-admitted what it re-attached.
    drop(recovering);
    if credential.is_none() {
        shared.trouble(format!(
            "{}: the credential of session {session_id} cannot be re-admitted",
            run.item
        ));
    }
    let session_dir = SessionDir(
        shared
            .options
            .work_dir
            .join("sessions")
            .join(session_id.as_str()),
    );
    let (tail_file, kept) =
        TailFile::reopen(tail_path(&shared.options.work_dir, session_id.as_str()));
    let up = kept.lines().any(|line| {
        runner
            .live_entries(line)
            .iter()
            .any(|e| matches!(e, LiveEntry::Started { .. }))
    });
    // The provider's id of a runner that does not assign (#299): the one on the run row, and
    // what the tail kept from the start reports, which a daemon that died before storing it
    // read already. The follower stores it, or refuses another.
    let assigns = runner.assigns_session_id();
    let mut bound = ProviderBinding::new(
        assigns,
        run_row
            .provider_session
            .as_deref()
            .and_then(|id| SessionId::parse(id).ok()),
    );
    for line in kept.lines() {
        if let Some(reported) = runner.session_id(line) {
            bound.report(reported);
        }
    }
    // The background tasks it started before the restart are still counted.
    // Mutant (`mutant_loop_background_lost_on_reattach`): the count starts from zero.
    let mut background = BackgroundTasks::default();
    if !bosun_mutant::mutant!("mutant_loop_background_lost_on_reattach") {
        for line in kept.lines() {
            background.observe(runner.background(line));
        }
    }
    let git_repo = Git::new(&claimed.workdir);
    // Mutant (`mutant_loop_attach_range_from_base`): the run row's start head is ignored.
    let recorded = run_row
        .start_sha
        .clone()
        .filter(|_| !bosun_mutant::mutant!("mutant_loop_attach_range_from_base"));
    let start_head = match recorded {
        Some(sha) => Some(sha),
        // A run row from before `start_sha`: the end of the attempt's previous session, else
        // the item's base.
        None => fallback_start(shared, claimed, run).await,
    };
    let key = spawned.tree.key();
    set_child(&run.child, Some(key));
    record_child(shared, run, key).await;
    shared
        .deps
        .leases
        .set_shim(&Holder::Item(run.item.clone()), Some(record.shim));
    let shim_run = ShimRun {
        record: PathBuf::from(&process.record_path),
        shim: record.shim,
        written: (process.stdout_offset, process.stderr_offset),
        written_at: Instant::now(),
    };
    let guard = Guard::reattach(
        repo,
        claimed,
        &runner,
        &session_dir.0,
        &shim_run.record,
        run,
    )
    .await;
    crate::log::log!(
        "bosund: {}: re-attached session {session_id} under shim pid {} at offsets {}/{}",
        run.item,
        record.shim.pid,
        process.stdout_offset,
        process.stderr_offset
    );
    let following = Following {
        runner,
        guard,
        session_id,
        credential,
        session_dir,
        under_shim: true,
        shim_run: Some(shim_run),
        tail_file,
        tail: Tail::from_text(&kept),
        background,
        up,
        start_head,
        git_repo,
        await_hello: false,
        consumed: (process.stdout_offset, process.stderr_offset),
        spawned_at: None,
        spawning: Instant::now(),
        identity: repo.identity.clone(),
        provider: claimed.asked.provider.clone(),
        bound,
    };
    follow(shared, run, following, spawned, kill).await
}

/// Restores the per-tool call counts `run`'s attempt made before the restart, from its stored
/// `agent_call` rows (refused ones count, as they did when made): the caps go on across the
/// restart (#8). A store that cannot be read is trouble, and the caps start from zero.
async fn restore_calls(shared: &Shared, run: &Run) {
    // Mutant (`mutant_agent_caps_reset_on_readmit`): the stored counts are not restored.
    if bosun_mutant::mutant!("mutant_agent_caps_reset_on_readmit") {
        return;
    }
    match shared.deps.reader.agent_calls(&run.item).await {
        Ok(rows) => {
            let mut counts: HashMap<Tool, u32> = HashMap::new();
            for row in rows.iter().filter(|r| r.attempt == run.attempt) {
                *counts.entry(tool_of(&row.kind)).or_insert(0) += 1;
            }
            shared
                .deps
                .credentials
                .restore_calls(&run.item, run.attempt, counts);
        }
        Err(e) => shared.trouble(format!(
            "{}: the agent calls of attempt {} cannot be read, its caps start from zero: {e}",
            run.item, run.attempt
        )),
    }
}

/// The start of a re-attached session's commit range when its run row does not record it (a
/// row written before `run.start_sha`): the end of the attempt's previous session, else the
/// item's base.
async fn fallback_start(shared: &Shared, claimed: &Claimed, run: &Run) -> Option<String> {
    let runs = shared.deps.reader.runs(&run.item).await.unwrap_or_default();
    runs.iter()
        .rev()
        .filter(|r| r.attempt == run.attempt && r.spawn < run.spawn)
        .find_map(|r| r.head_sha.clone())
        .or_else(|| {
            Some(
                claimed
                    .worktree
                    .as_ref()
                    .map_or_else(|| claimed.base.head.clone(), |w| w.worktree.base.clone()),
            )
        })
}

/// Rebuilds the commit environment from daemon configuration and the run's trailer values.
/// Nothing is taken from the agent's files. Git hooks are disabled by the tool itself.
async fn restored_commit_env(
    shared: &Shared,
    repo: &Repo,
    identity: &bosun_config::Identity,
    claimed: &Claimed,
    run: &Run,
    id: &SessionId,
) -> CommitEnv {
    let trailers = Trailers {
        item: run.item.0.clone(),
        run: git::run_label(run.attempt, run.spawn),
        session: id.to_string(),
    };
    let repo = repo.clone();
    let identity = identity.clone();
    let work_dir = shared.options.work_dir.clone();
    let checkout = claimed.workdir.clone();
    let restored = blocking(move || {
        let bundle = identity::bundle(&repo.identity, &identity, &repo.path)?;
        let mut env = identity::agent_env(&bundle, &work_dir).map_err(|e| e.to_string())?;
        for (name, value) in Hooks::env(&trailers, &checkout.to_string_lossy()) {
            env.add_session_var(&name, value);
        }
        Ok::<Vec<_>, String>(env.iter().map(|(k, v)| (k.into(), v.to_owned())).collect())
    })
    .await;
    match restored {
        Ok(env) => Arc::new(env.into()),
        Err(e) => {
            shared.trouble(format!("{}: the session's git environment: {e}", run.item));
            CommitEnv::default()
        }
    }
}

/// The binding of the credential of session `id` of `run` (#63). `commit_env` is the session's
/// git environment for `agent.commit` (#299), filled once the session's environment is built.
fn binding(
    shared: &Shared,
    repo: &Repo,
    claimed: &Claimed,
    run: &Run,
    id: &SessionId,
    commit_env: CommitEnv,
    on_blocking: Box<dyn Fn() + Send + Sync>,
) -> Binding {
    Binding {
        identity: repo.identity.clone(),
        item: run.item.clone(),
        attempt: run.attempt,
        session: id.to_string(),
        repo: repo.path.clone(),
        checkout: claimed.workdir.clone(),
        worktree: claimed
            .worktree
            .as_ref()
            .map(|w| crate::agent::OwnWorktree {
                clone: w.workspace.clone_path(),
                admin: w.worktree.admin.clone(),
            }),
        commit_env,
        policy: repo.policy.clone(),
        allow_protected: claimed.snapshot.contract.allow_protected.clone(),
        commit_lock: tokio::sync::Mutex::new(()),
        writer: shared.deps.writer.clone(),
        reader: shared.deps.reader.clone(),
        on_blocking,
    }
}

/// Starts `spec` under a copy of the session shim, in `dir` (which must not exist yet: a
/// resumed session has a new spawn number), capped at [`Run::shim_cap`].
async fn spawn_under_shim(
    shared: &Arc<Shared>,
    run: &Run,
    spec: &ChildSpec,
    dir: &Path,
) -> Result<bosun_proc::Spawned, Unspawned> {
    let (found, daemon_dir) = (
        shared.options.shim.clone(),
        shared.options.daemon_dir.clone(),
    );
    let copy = blocking(move || install_shim(&found, &daemon_dir))
        .await
        .map_err(|e| Unspawned::Prepare(format!("the session shim cannot be installed: {e}")))?;
    let shim = ShimSpawner::new(copy, dir, run.shim_cap);
    let (sessions, spec, dir) = (
        shared.deps.sessions.clone(),
        spec.clone(),
        dir.to_path_buf(),
    );
    blocking(move || {
        std::fs::create_dir(&dir)
            .map_err(|e| Unspawned::Prepare(format!("{}: {e}", dir.display())))?;
        sessions
            .spawn_in(&shim, &spec, &dir)
            .map_err(|e| Unspawned::Spawn(format!("through the session shim: {e}")))
    })
    .await
}

/// Why a session's agent was not started, by the step that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unspawned {
    /// What the daemon prepares for the spawn: the shim's copy, the shim's directory.
    Prepare(String),
    /// The spawn of the agent itself (under the shim or not).
    Spawn(String),
}

impl Unspawned {
    fn message(&self) -> &str {
        match self {
            Self::Prepare(e) | Self::Spawn(e) => e,
        }
    }

    /// The end the fast-death breaker sees (#7): a failed spawn is the agent's fast death
    /// ([`unstarted`]); what the daemon could not prepare is not the agent's, and unobserved.
    fn session_end(&self) -> Option<SessionEnd> {
        match self {
            // Mutant (`mutant_breaker_counts_shim_install`): a shim the daemon cannot install
            // counts as the agent's fast death.
            Self::Prepare(_) if bosun_mutant::mutant!("mutant_breaker_counts_shim_install") => {
                unstarted()
            }
            Self::Prepare(_) => None,
            Self::Spawn(_) => unstarted(),
        }
    }
}

/// The `process` row of the session's shim in `dir`, with the shim's key once it is known; with
/// none, pid and start time 0, written before the spawn ([`Write::ProcessStarted`] fills them).
fn new_process(
    run: &Run,
    session_id: &SessionId,
    credential: &crate::agent::Issued,
    dir: &Path,
    shim: Option<bosun_proc::ProcessKey>,
) -> NewProcess {
    NewProcess {
        item: run.item.clone(),
        attempt: run.attempt,
        spawn: run.spawn,
        session_key: session_id.to_string(),
        pid: shim.map_or(0, |k| k.pid),
        pid_started_ms: shim.map_or(0, |k| k.start.raw().cast_signed()),
        record_path: session_record(dir).to_string_lossy().into_owned(),
        credential_digest: Some(credential.digest().to_vec()),
        started_ms: now_ms(),
    }
}

/// Marks the `process` row of the shim whose record is `record` gone.
async fn process_gone(shared: &Shared, run: &Run, record: &Path) {
    let gone = Write::ProcessGone {
        record_path: record.to_string_lossy().into_owned(),
        at_ms: now_ms(),
    };
    if let Err(e) = shared.deps.writer.write(vec![gone]).await {
        shared.trouble(format!("{}: the end of the session's shim: {e}", run.item));
    }
}

/// After the spawn under the shim in `dir`: the shim's pid and start time on its `process` row
/// (written before the spawn) and the lease journal's shim. `None` when the shim's record
/// cannot be read (reported; the row is marked gone and the session goes on unrecorded).
async fn record_shim(
    shared: &Shared,
    run: &Run,
    session_id: &SessionId,
    credential: &crate::agent::Issued,
    dir: &Path,
) -> Option<ShimRun> {
    let path = session_record(dir);
    let record = match Record::read(&path) {
        Ok(record) => record,
        Err(e) => {
            shared.trouble(format!(
                "{}: the shim's record {}: {e}",
                run.item,
                path.display()
            ));
            if !bosun_mutant::mutant!("mutant_loop_process_row_after_spawn") {
                process_gone(shared, run, &path).await;
            }
            return None;
        }
    };
    let write = if bosun_mutant::mutant!("mutant_loop_process_row_after_spawn") {
        Write::Process(new_process(
            run,
            session_id,
            credential,
            dir,
            Some(record.shim),
        ))
    } else {
        Write::ProcessStarted {
            record_path: path.to_string_lossy().into_owned(),
            pid: record.shim.pid,
            pid_started_ms: record.shim.start.raw().cast_signed(),
        }
    };
    if let Err(e) = shared.deps.writer.write(vec![write]).await {
        shared.trouble(format!("{}: the session's shim: {e}", run.item));
        return None;
    }
    shared
        .deps
        .leases
        .set_shim(&Holder::Item(run.item.clone()), Some(record.shim));
    Some(ShimRun {
        record: path,
        shim: record.shim,
        written: (0, 0),
        written_at: Instant::now(),
    })
}

/// The session under the shim has ended: waits a little for the shim to exit, marks its row
/// gone and takes it off the lease journal. Whether the shim capped the session.
async fn shim_ended(shared: &Shared, run: &Run, shim_run: &ShimRun) -> bool {
    let deadline = Instant::now() + SHIM_EXIT;
    while bosun_proc::is_running(shim_run.shim) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let capped = Record::read(&shim_run.record).is_ok_and(|r| r.capped);
    shared
        .deps
        .leases
        .set_shim(&Holder::Item(run.item.clone()), None);
    process_gone(shared, run, &shim_run.record).await;
    capped
}

fn set_child(slot: &ChildSlot, key: Option<bosun_proc::ProcessKey>) {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = key;
}

fn mode_name(mode: SpawnMode) -> &'static str {
    match mode {
        SpawnMode::Fresh => "fresh",
        SpawnMode::Resume => "resume",
        SpawnMode::Reset => "reset",
    }
}

/// The count of the background tasks a session left running at its exit (#201), for its run
/// row, logged when it is not zero. A session the daemon killed counts the tasks live when it
/// was killed: they were cut off.
fn background_left(run: &Run, background: &BackgroundTasks) -> Option<u32> {
    let out = background.out();
    if out > 0 {
        crate::log::log!(
            "bosund: {}: the session ended with {out} background tasks still running",
            run.item
        );
    }
    // Mutant (`mutant_loop_background_not_written`): the count is not written.
    (!bosun_mutant::mutant!("mutant_loop_background_not_written")).then_some(out)
}

/// Records the end of a session: the run row's exit and HEAD, its commit range (#72), the tool
/// calls its CLI denied (#7), read from its tail by the caller, and the background tasks it
/// left running at exit (#201), the account's window it ran into (#10), and why it ended as it
/// did (a crash's reason, #308), all in one batch.
#[allow(clippy::too_many_arguments)]
async fn end(
    shared: &Shared,
    run: &Run,
    exit: Exit,
    start_head: Option<&str>,
    git_repo: &Git,
    denials: &[Denial],
    background_out: Option<u32>,
    window: Option<LimitWindow>,
    reason: Option<String>,
    guard: Option<command_guard::Refusal>,
) {
    let _t = shared
        .deps
        .timings
        .span(&run.item, run.attempt, Step::SessionEnd);
    let (head, commits) = {
        let git_repo = git_repo.clone();
        let start = start_head.map(str::to_owned);
        blocking(move || {
            let head = git::head(&git_repo).ok();
            let commits = match (&start, &head) {
                (Some(start), Some(head)) => git::range(&git_repo, start, head).ok(),
                _ => None,
            };
            (head, commits)
        })
        .await
    };
    let mut writes = vec![Write::RunEnded(RunEnd {
        item: run.item.clone(),
        attempt: run.attempt,
        spawn: run.spawn,
        exit,
        head_sha: head.clone(),
        ended_ms: now_ms(),
        background_out,
        reason,
        resume_note: guard.as_ref().map(command_guard::Refusal::note),
    })];
    if let (Some(base), Some(head), Some(commits)) = (start_head, head, commits) {
        writes.push(Write::RunCommits(RunCommits {
            item: run.item.clone(),
            attempt: run.attempt,
            spawn: run.spawn,
            base_sha: base.to_owned(),
            head_sha: head,
            commits,
        }));
    }
    // Mutant (`mutant_loop_denials_not_written`): the session's denials are not stored.
    if (!denials.is_empty() || guard.is_some())
        && !bosun_mutant::mutant!("mutant_loop_denials_not_written")
    {
        writes.push(Write::RunDenials(RunDenials {
            item: run.item.clone(),
            attempt: run.attempt,
            spawn: run.spawn,
            denials: denials
                .iter()
                .map(|d| DeniedCall {
                    source: DenialSource::Permission,
                    tool: d.tool.clone(),
                    target: d.target.clone(),
                    reason: d.reason.clone(),
                })
                .chain(guard.map(|guard| DeniedCall {
                    source: DenialSource::Hook,
                    tool: "shell".to_owned(),
                    target: Some(guard.command.chars().take(Denial::TARGET_CAP).collect()),
                    reason: Some("guard".to_owned()),
                }))
                .collect(),
        }));
    }
    // Mutant (`mutant_loop_window_not_written`): the window is dropped.
    if let Some(window) =
        window.filter(|_| !bosun_mutant::mutant!("mutant_loop_window_not_written"))
    {
        writes.push(Write::LimitWindow(window));
    }
    if let Err(e) = shared.deps.writer.write(writes).await {
        shared.trouble(format!("{}: the end of the session: {e}", run.item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration whose repository `demo` has `model = 'opus'` and `effort = 'low'`, and
    /// whose identity `test` has the presets `presets` (TOML tables, appended).
    fn preset_config(dir: &Path, presets: &str) -> Config {
        for sub in ["claude", "codex", "db", "repo"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let text = format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\ncodex_home = '{}'\n\n\
             [repo.demo]\npath = '{}'\nidentity = 'test'\n\
             queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\neffort = 'low'\n\n\
             {presets}",
            dir.join("claude").display(),
            dir.join("db").join("bosun.db").display(),
            dir.join("codex").display(),
            dir.join("repo").display(),
            dir.join("board.toml").display(),
        );
        bosun_config::parse(&text, &bosun_config::SystemProbe::new()).unwrap()
    }

    fn asked(preset: Option<&str>, model: &str, effort: &str) -> Asked {
        Asked {
            provider: "claude".to_owned(),
            preset: preset.map(str::to_owned),
            first: None,
            model: Some(model.to_owned()),
            effort: Some(effort.to_owned()),
        }
    }

    /// #9: a card's preset label picks that preset; a card without one gets `medium`, and with
    /// no `medium` the repository's keys as before. Under a preset the card's keys win, and a
    /// preset without `effort` falls back to the repository's (`mutant_loop_preset_label_ignored`,
    /// `mutant_loop_preset_no_medium`).
    #[test]
    fn the_preset_is_the_label_else_medium_else_the_repository_and_a_card_key_wins() {
        let dir = tempfile::tempdir().unwrap();
        let medium = "[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\
                      effort = 'medium'\n\n";
        let high = "[identity.test.preset.high]\nprovider = 'claude'\nmodel = 'fable'\n\n";
        let config = preset_config(dir.path(), &format!("{medium}{high}"));
        let place = preset_place(&config);
        let plain = bosun_queue::Contract::parse_block("verdict = 'true'\n").unwrap();
        let keyed = bosun_queue::Contract::parse_block(
            "verdict = 'true'\nmodel = 'haiku'\neffort = 'max'\n",
        )
        .unwrap();
        let labels = |l: &[&str]| l.iter().map(|&l| l.to_owned()).collect::<Vec<_>>();

        let medium_asked = asked(Some("medium"), "sonnet", "medium");
        assert_eq!(session_asked(&plain, &[], place), medium_asked);
        assert_eq!(
            session_asked(&plain, &labels(&["bug"]), place),
            medium_asked
        );
        assert_eq!(
            session_asked(&plain, &labels(&["high"]), place),
            asked(Some("high"), "fable", "low"),
            "a preset without an effort takes the repository's"
        );
        assert_eq!(
            session_asked(&keyed, &labels(&["bug", "high"]), place),
            asked(Some("high"), "haiku", "max"),
            "the card's keys win over its preset"
        );

        let config = preset_config(dir.path(), high);
        let place = preset_place(&config);
        assert_eq!(
            session_asked(&plain, &[], place),
            asked(None, "opus", "low"),
            "with no `medium`, no preset"
        );

        let config = preset_config(dir.path(), "");
        let place = preset_place(&config);
        let effort =
            bosun_queue::Contract::parse_block("verdict = 'true'\neffort = 'high'\n").unwrap();
        assert_eq!(
            session_asked(&effort, &labels(&["high"]), place),
            asked(None, "opus", "high")
        );
    }

    fn preset_place(config: &Config) -> Place<'_> {
        settings_place(
            "demo",
            &config.repos["demo"],
            &config.identities["test"].presets,
            &config.budget,
        )
    }

    /// #299: the provider of a claim follows the card settings.
    #[test]
    fn the_provider_is_the_presets_else_the_runner_else_claude() {
        let dir = tempfile::tempdir().unwrap();
        let fast = "[identity.test.preset.fast]\nprovider = 'codex'\nmodel = 'gpt'\n\n";
        let config = preset_config(dir.path(), fast);
        let place = preset_place(&config);
        let plain = bosun_queue::Contract::parse_block("verdict = 'true'\n").unwrap();
        let runner =
            bosun_queue::Contract::parse_block("verdict = 'true'\nrunner = 'agy'\n").unwrap();
        let fast_label = ["fast".to_owned()];
        let provider = |c, l: &[String]| session_asked(c, l, place).provider;
        assert_eq!(provider(&plain, &fast_label), "codex");
        assert_eq!(provider(&runner, &fast_label), "codex", "the preset's wins");
        assert_eq!(provider(&runner, &[]), "agy");
        assert_eq!(provider(&plain, &[]), "claude");
    }

    /// #9: what a claim's sessions ask for is stored with its snapshot row and read back after
    /// a restart; a row written before the presets reads as none (`mutant_loop_preset_not_stored`).
    #[test]
    fn the_asked_model_and_effort_survive_the_snapshot_row() {
        use super::super::claim::{asked_from_json, contract_json};
        let contract = bosun_queue::Contract::parse_block("verdict = 'true'\n").unwrap();
        let with = Asked {
            first: Some("medium".to_owned()),
            ..asked(Some("high"), "fable", "xhigh")
        };
        assert_eq!(
            asked_from_json(&contract_json(&contract, &with)),
            Some(with)
        );
        let without = Asked {
            provider: "codex".to_owned(),
            preset: None,
            first: None,
            model: Some("opus".to_owned()),
            effort: None,
        };
        let json = contract_json(&contract, &without);
        let stored = serde_json::from_str::<serde_json::Value>(&json).unwrap();
        assert_eq!(stored.get("preset_first"), Some(&serde_json::Value::Null));
        assert_eq!(asked_from_json(&json), Some(without));
        assert_eq!(
            asked_from_json(r#"{"verdict":"true","preset":null,"session_model":"opus"}"#),
            Some(Asked {
                provider: "claude".to_owned(),
                preset: None,
                first: None,
                model: Some("opus".to_owned()),
                effort: None,
            }),
            "a row written before the provider and the first preset"
        );
        assert_eq!(
            asked_from_json(r#"{"verdict":"true","model":null,"session_model":"opus"}"#),
            None,
            "a row written before the presets"
        );
    }

    #[test]
    fn an_overload_or_a_short_rate_limit_parks_for_minutes_not_hours() {
        const T: i64 = 946_684_800_000;
        for busy in [
            bosun_runner::Exit::Overloaded,
            bosun_runner::Exit::RateLimited,
        ] {
            assert_eq!(
                exit_of(&busy, T),
                Exit::Limit {
                    reset_ms: Some(T + 120_000)
                },
                "{busy:?}"
            );
        }
        assert!(BUSY_BACKOFF <= Duration::from_mins(5));
        let window = bosun_runner::Exit::Limit {
            reset: None,
            window: Some("five_hour".to_owned()),
        };
        assert_eq!(exit_of(&window, T), Exit::Limit { reset_ms: None });
    }

    /// #10: only a window limit with a reset is an account's window, of the window named
    /// (`other` when none was) and first seen now, as reported; a limit without a reset, an
    /// overload, a short rate limit and every other exit are none
    /// (`mutant_loop_busy_is_window`: an overload and a short rate limit are windows).
    #[test]
    fn only_a_window_limit_with_a_reset_is_a_window() {
        const T: i64 = 946_684_800_000;
        const R: u64 = 946_706_400;
        let reset = Some(UNIX_EPOCH + Duration::from_secs(R));
        let named = bosun_runner::Exit::Limit {
            reset,
            window: Some("five_hour".to_owned()),
        };
        let expected = LimitWindow {
            provider: "claude".to_owned(),
            kind: "five_hour".to_owned(),
            start_ms: T,
            reset_ms: 946_706_400_000,
            source: WindowSource::Reported,
        };
        assert_eq!(window_of(&named, "claude", T), Some(expected.clone()));
        let unnamed = bosun_runner::Exit::Limit {
            reset,
            window: None,
        };
        assert_eq!(
            window_of(&unnamed, "claude", T),
            Some(LimitWindow {
                kind: "other".to_owned(),
                ..expected
            })
        );
        for none in [
            bosun_runner::Exit::Limit {
                reset: None,
                window: Some("five_hour".to_owned()),
            },
            bosun_runner::Exit::Overloaded,
            bosun_runner::Exit::RateLimited,
            bosun_runner::Exit::Ok,
            bosun_runner::Exit::Auth,
            bosun_runner::Exit::Crash {
                reason: "exit code 1".to_owned(),
            },
        ] {
            assert_eq!(window_of(&none, "claude", T), None, "{none:?}");
        }
    }

    /// #7: what the daemon could not prepare for the spawn under the shim (the shim's copy, its
    /// directory) is not the agent's fast death, and the breaker does not observe it; a spawn
    /// that failed is (`mutant_breaker_counts_shim_install`: a failed install counts;
    /// `mutant_breaker_blind_to_spawn_failure`: a failed spawn does not).
    #[test]
    fn a_shim_the_daemon_cannot_install_is_not_a_fast_death() {
        let prepare = Unspawned::Prepare("the session shim cannot be installed: locked".into());
        assert_eq!(prepare.session_end(), None);
        assert_eq!(
            Unspawned::Prepare("shim-s1: exists".into()).session_end(),
            None
        );
        assert_eq!(
            Unspawned::Spawn("through the session shim: not found".into()).session_end(),
            Some(SessionEnd {
                crashed: true,
                by_itself: true,
                lived: Duration::ZERO,
                command_guard: None,
            })
        );
    }

    /// #299: a session of a runner that does not assign is bound to the first id it reports,
    /// stored once; the same id again is nothing, another is the refusal, naming both. One
    /// bound by its row (a resume, a re-attach) is not stored again. A runner that assigns binds
    /// nothing.
    #[test]
    fn a_session_is_bound_to_the_first_provider_id_it_reports() {
        let id =
            |n: u8| SessionId::parse(&format!("00000000-0000-4000-8000-00000000000{n}")).unwrap();
        let item = ItemId::new("local:demo#1");
        let mut fresh = ProviderBinding::new(false, None);
        assert_eq!(fresh.unstored(), None);
        fresh.report(id(1));
        assert_eq!(fresh.unstored(), Some(id(1)));
        assert_eq!(fresh.unstored(), None, "stored once");
        fresh.report(id(1));
        assert_eq!(fresh.refusal(&item), None);
        fresh.report(id(2));
        let refusal = fresh.refusal(&item).unwrap();
        assert!(
            refusal.contains(id(1).as_str()) && refusal.contains(id(2).as_str()),
            "{refusal}"
        );

        let mut resumed = ProviderBinding::new(false, Some(id(3)));
        assert_eq!(resumed.unstored(), None, "on its row already");
        resumed.report(id(4));
        assert!(resumed.refusal(&item).is_some());

        let mut claude = ProviderBinding::new(true, None);
        claude.report(id(5));
        claude.report(id(6));
        assert_eq!((claude.unstored(), claude.refusal(&item)), (None, None));
    }

    /// #7: a refused lease and an identity refusal end the session with their own events and
    /// no end for the fast-death breaker: the agent never ran.
    #[test]
    fn an_early_return_for_a_refusal_reports_no_session_end() {
        for event in [
            Event::ConfigChanged,
            Event::IdentityRefused {
                attempt: 2,
                spawn: 3,
            },
        ] {
            assert_eq!(refused(event.clone()), (event, None));
        }
    }

    #[test]
    fn the_shim_cap_is_the_remaining_wall_budget_or_a_day() {
        assert_eq!(
            shim_cap(Some(Duration::from_hours(2)), Duration::from_mins(30)),
            Duration::from_mins(90)
        );
        assert_eq!(
            shim_cap(Some(Duration::from_hours(2)), Duration::from_hours(3)),
            Duration::ZERO
        );
        assert_eq!(
            shim_cap(None, Duration::from_mins(30)),
            Duration::from_hours(24)
        );
    }

    #[test]
    fn the_cards_allowance_lifts_the_protection_it_overlaps() {
        let protected: BTreeSet<String> = ["docs/frozen", "harness.rs", ".gitignore", "tests/data"]
            .map(str::to_owned)
            .into();
        let left = |allowed: &[&str]| {
            let allowed: Vec<String> = allowed.iter().map(|a| (*a).to_owned()).collect();
            // Every allowance a file: only the segments decide.
            editable_protection(&protected, &allowed, |_| true)
        };
        let all: Vec<String> = protected.iter().cloned().collect();
        assert_eq!(left(&[]), all);
        // Under the entry, the entry itself, above it; case ignored.
        for allowed in ["docs/frozen/a.md", "Docs/Frozen", "docs", "./docs/"] {
            assert_eq!(
                left(&[allowed]),
                [".gitignore", "harness.rs", "tests/data"],
                "{allowed}"
            );
        }
        // A sibling with a shared prefix overlaps nothing.
        assert_eq!(left(&["docs/frozen2"]), all);
        // A bare name is lifted by a path it protects.
        assert_eq!(
            left(&["src/HARNESS.rs", "sub/.gitignore"]),
            ["docs/frozen", "tests/data"]
        );
        assert_eq!(left(&["src/harness.rs.bak"]), all);
    }

    /// The policy's bare names and a path entry, as a repository's.
    fn bare_and_path() -> BTreeSet<String> {
        [".gitignore", "harness.rs", "docs/frozen"]
            .map(str::to_owned)
            .into()
    }

    /// `allow-protected = ["web"]`, a directory: the guard lets the card edit `web/.gitignore`,
    /// so no bare name keeps a deny rule that would refuse it; a path entry it does not overlap
    /// stays (`mutant_loop_bare_name_ignores_directory_allowance`: `.gitignore` and
    /// `harness.rs` stay). A path that does not exist yet lifts them as well.
    #[test]
    fn a_directory_allowance_lifts_a_bare_name_under_it() {
        let protected = bare_and_path();
        let files = ["deny.toml", "web/index.html"];
        let is_file = |path: &str| files.contains(&path);
        for allowance in ["web", "./web/", "web/new"] {
            assert_eq!(
                editable_protection(&protected, &[allowance.to_owned()], is_file),
                ["docs/frozen"],
                "{allowance}"
            );
        }
    }

    /// `allow-protected = ["deny.toml"]`, a regular file: it holds no `.gitignore`, so the bare
    /// names keep their deny rules.
    #[test]
    fn a_file_allowance_keeps_the_bare_names() {
        let protected = bare_and_path();
        let is_file = |path: &str| path == "deny.toml";
        assert_eq!(
            editable_protection(&protected, &["deny.toml".to_owned()], is_file),
            [".gitignore", "docs/frozen", "harness.rs"]
        );
    }

    #[test]
    fn only_whole_lines_count_toward_an_offset() {
        assert_eq!(whole_line(b"{}\r\n"), 4);
        assert_eq!(whole_line(b"cut sho"), 0);
    }
}
