//! The agent's side of the API (#7, #63): the per-session credential and the `agent.*` methods.
//!
//! # The credential
//!
//! The executor issues one credential per session, at spawn, bound to the session's identity,
//! item, attempt and session id ([`Credentials::issue`]); it reaches the session through the
//! per-session MCP configuration (#64 writes the server's side). It is 32 bytes from the OS's
//! random source. Only its SHA-256 digest is kept, in the daemon's memory; the text never. A
//! daemon restart kills the session in stage 1 (#7), so nothing needs to survive one there. In
//! worktree mode (#8, E10) a session goes on under its shim across a restart: the digest is
//! also on its `process` row, and the restarted daemon admits it again with the session's
//! binding ([`Credentials::readmit`]), with the per-tool counts its attempt made before the
//! restart read back from the store ([`Credentials::restore_calls`]). The [`Issued`] handle
//! revokes it when dropped, which the session does as soon as its process is gone, on every
//! path.
//!
//! Between the restarted daemon's start and that re-admission the session's `bosun-mcp` may
//! call: every loop holds a [`Recovering`] guard from its creation until its recovery has
//! ended (and re-admitted the session it re-attached), and while any guard is held an unknown
//! credential is refused with `RECOVERING`, which `bosun-mcp` retries, instead of
//! `UNAUTHORIZED`, which it does not. A live credential naming another item is `UNAUTHORIZED`
//! whatever the guards.
//!
//! Limitation: the guard is not bounded in time. A loop whose recovery never ends (its board
//! stays unreachable, so `recover` keeps failing) holds its guard until the daemon stops, and
//! meanwhile every unknown credential daemon-wide, of any repository, is `RECOVERING`: a
//! `bosun-mcp` holding a credential that is gone for good (its session's item was settled
//! before the restart) retries each call for its full 60 s before it fails, instead of failing
//! at once. Nothing is admitted that should not be; only that failure is slow.
//!
//! A request carrying a credential may call `agent.*` only, and `agent.*` admits nothing but a
//! live credential naming its own item ([`crate::api`] refuses the rest).
//!
//! # The calls
//!
//! Every call of a tool is a row of `agent_call`, bound to the credential's attempt and to the
//! commit HEAD resolves to at the time of the call (read through `bosun-git`'s hooks-disabled
//! invoker). Each tool has a per-attempt cap ([`cap`]), counted across the attempt's sessions:
//! a call over it is refused, and still recorded, as refused. A blocking question, once
//! recorded, is handed to the repository's loop, which records the transition to Needs you and
//! ends the session after its grace period. A summary is recorded and nothing else: whatever it
//! says, it moves nothing.
//!
//! # The commit tool
//!
//! `agent.commit` (#299) is a fourth tool, offered only by a `bosun-mcp` started with
//! `--commit-tool`: the daemon passes the flag to the sessions of the providers in
//! [`Options::commit_tool`](crate::executor::Options), meant for Codex, whose sandbox refuses
//! the linked worktree's gitdir (`index.lock`: permission denied) while ordinary writes in the
//! worktree work. The verdict judges only committed work, so such a session could never pass
//! without it. Claude sessions commit themselves and keep the three tools.
//!
//! The daemon commits as the session would have: in the attempt's own checkout (the item's
//! worktree), under the session's own git environment (the identity's agent
//! environment and the trailer values). Every git command of the tool (the check of the git
//! directory, `add`, the staged listing, the protected check, `reset`, `commit` and the read
//! of the new HEAD) runs under that one environment and nothing of the daemon's, so all of
//! them resolve the same repository, index and configuration. On re-attach, the daemon
//! rebuilds the environment from the identity configuration and the recorded session.
//!
//! The commit runs outside the agent's sandbox, as the daemon's user, so nothing the session
//! could have written is executed or trusted there (#308):
//!
//! - **No hook runs.** Every command of the tool is given `core.hooksPath` = the null device
//!   (after the session's injected one, so it wins) and `core.fsmonitor=false`, and the commit
//!   is `--no-verify`. A hooks directory the repository configures may be tracked in the
//!   checkout (`.husky`) or be the clone's `hooks`, both of which a session can write; so the
//!   repository's own hooks (`pre-commit`, `commit-msg`, `prepare-commit-msg`, `post-commit`,
//!   `post-index-change`, ...) never run for the tool's commit, and the injected trailer hooks
//!   stay only for the commits an agent makes itself. The daemon adds the trailers instead: it
//!   appends `Item:`, `Run:` and `Session:` to the message itself, in Rust ([`trailed`]), by
//!   the rule the injected `prepare-commit-msg` applies with `git interpret-trailers` (`--where
//!   end --if-exists replace --if-missing add`), from the session's values. The trailers go
//!   after the last message paragraph before any `---` patch divider, replacing their keys
//!   in an existing trailer block. What a repository's `pre-commit` would
//!   have checked is enforced for a sandboxed agent by the verdict and the guards before it,
//!   not by the hook.
//! - **No command from the configuration** (#311). Git runs programs the configuration names;
//!   the configuration the tool's git reads may come from an `include.path` or `includeIf`
//!   naming a file the session can write. So every command after the check also gets
//!   `commit.gpgSign=false` (and the commit `--no-gpg-sign`: no `gpg.program`, no
//!   `gpg.ssh.defaultKeyCommand`), `gc.auto=0` and `maintenance.auto=false`, and no
//!   `interpret-trailers` runs (no `trailer.<t>.cmd`). A command-line `-c` is read after every
//!   configuration file and every file those include, so it wins whatever an include says.
//!   Filters: before staging, the tool lists every driver the configuration (with its
//!   includes) names (`git config --name-only --get-regexp '^filter\.'`) and gives every
//!   later command, for each one, an empty `clean`, `smudge` and `process` and
//!   `required=false`: git then applies no driver (an empty command is no command), while the
//!   built-in `text`/`eol` conversions still apply. So a path whose attribute names a driver
//!   (a `.gitattributes` line the session wrote, or Git LFS's `filter=lfs`) is staged as the
//!   working file is, unfiltered: a file Git LFS tracks is committed as its full content, not
//!   as a pointer. The overriding was chosen over staging through `hash-object --no-filters`
//!   and `update-index` because it keeps git's own `add -A` (the index's stat cache,
//!   deletions, modes, line endings). What it leaves: a driver first defined
//!   between the listing and the staging (an included file rewritten by a process the session
//!   left, in that window) is not overridden. In worktree mode the repository's
//!   configuration is the daemon's clone's, which includes no file of the checkout.
//! - **No nested repository.** Before staging, the tool refuses an index gitlink (including
//!   one from the base) or a nested `.git` reachable by staging. The Git invoker disables
//!   submodule recursion. After staging, the tool checks the index again and unstages and
//!   refuses a gitlink that appeared since the preflight.
//! - **Only the attempt's own repository, bound.** The tool commits only in an item's
//!   worktree: a session without one (the repository's own checkout) is refused, naming it,
//!   as is a worktree with no known administrative directory. The daemon stores that directory
//!   (`<common>/worktrees/<name>`) when it makes the worktree, before anything runs in it
//!   ([`bosun_git::worktree::Worktree::admin`]). For older rows it uses the clone's own
//!   `worktrees/*/gitdir` records. Before anything is staged, the checkout's
//!   `git rev-parse --absolute-git-dir` and `--git-common-dir` must be that directory and the
//!   clone's common directory (read in the clone, never in the checkout); a worktree whose
//!   `.git` file the session rewrote to name another repository is refused with both paths,
//!   nothing staged. Every command after the check runs with `GIT_DIR` and `GIT_WORK_TREE`
//!   set to the checked directories, so none of them finds the repository again through the
//!   checkout's `.git`, which a process the session left could rewrite after the check.
//!
//! It stages everything (`git add -A`); nothing staged is an error; a staged path the
//! repository protects and the snapshot's `allow-protected` does not list refuses the commit,
//! naming the paths, and is unstaged (`git reset -q --no-refresh`).
//! The guards before the verdict still run on what was committed. Calls of one session are
//! serialised; each is a row of kind `commit` with the commit made (none when it failed), under
//! its own cap.
//!
//! `bosun-mcp` retries a call whose answer it did not get (#8), so a call may arrive twice. A
//! blocking question the store already holds for the attempt, with the same text, is
//! acknowledged without a second row; and the loop is handed a blocking question at most once
//! per item and attempt in this daemon (a deduplicated one included, when this daemon has not
//! handed it yet: after a restart the previous daemon's transition was not recorded). Notes and
//! summaries are not deduplicated: a retried one may be a second row (of a summary, the last
//! call wins anyway).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    API_VERSION, AgentAck, AgentCommitParams, AgentCommitResult, AgentHelloResult,
    AskQuestionParams, Method, NoteParams, SubmitSummaryParams, method,
};
use bosun_core::ItemId;
use bosun_git::CheckoutOptions;
use bosun_store::{AgentCall, AgentCallKind, Reader, Write, Writer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::api::call;

/// The prefix of every credential, so one is recognisable in a configuration file.
const PREFIX: &str = "bosun-agent-";

/// A tool of the agent, for its rate cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tool {
    Question,
    Summary,
    Note,
    Commit,
}

/// The most calls of `tool` one attempt may make. A blocking question ends the session, so the
/// question cap mostly bounds non-blocking ones; the summary may be revised as work goes on; a
/// commit is one call per commit.
pub(crate) const fn cap(tool: Tool) -> u32 {
    match tool {
        Tool::Question => 5,
        Tool::Summary => 20,
        Tool::Note => 30,
        Tool::Commit => 50,
    }
}

/// The environment a session's own git runs under (the identity's agent environment, the
/// trailer hooks' configuration and values), as name and value pairs: what the daemon's
/// commit for the session runs under (#299). Set once the session's environment is built.
pub(crate) type CommitEnv = Arc<OnceLock<Vec<(OsString, OsString)>>>;

/// What a credential is bound to.
pub(crate) struct Binding {
    pub(crate) identity: String,
    pub(crate) item: ItemId,
    pub(crate) attempt: u32,
    pub(crate) session: String,
    /// The repository's checkout, for HEAD at the time of a call.
    pub(crate) repo: PathBuf,
    /// The attempt's own checkout, where `agent.commit` commits: the item's worktree in
    /// worktree mode, else the repository's checkout.
    pub(crate) checkout: PathBuf,
    /// The item's worktree, in worktree mode: the repository `agent.commit` commits to. `None`
    /// when the checkout is the repository's own (`repo`): the tool then refuses (#311).
    pub(crate) worktree: Option<OwnWorktree>,
    /// The session's git environment, for `agent.commit`; the call is refused while it is unset.
    pub(crate) commit_env: CommitEnv,
    /// The repository's permission policy: the protected paths `agent.commit` refuses.
    pub(crate) policy: bosun_config::Policy,
    /// The snapshot's `allow-protected`: the protected paths the item may change.
    pub(crate) allow_protected: Vec<String>,
    /// One `agent.commit` of the session at a time.
    pub(crate) commit_lock: tokio::sync::Mutex<()>,
    /// The identity's store.
    pub(crate) writer: Writer,
    /// The identity's store, read: a retried blocking question is found there.
    pub(crate) reader: Reader,
    /// Hands a recorded blocking question to the repository's loop.
    pub(crate) on_blocking: Box<dyn Fn() + Send + Sync>,
}

/// The item's worktree as the daemon made it, for `agent.commit` (#308, #311).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnWorktree {
    /// The daemon's clone the worktree is made off: its common directory is read from here.
    pub(crate) clone: PathBuf,
    /// The worktree's administrative directory (`<common>/worktrees/<name>`), recorded when
    /// the worktree was made; `None` for a worktree rebuilt from its record after a restart,
    /// for which the tool refuses.
    pub(crate) admin: Option<PathBuf>,
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binding")
            .field("identity", &self.identity)
            .field("item", &self.item)
            .field("attempt", &self.attempt)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// A live credential: its binding, and whether its server said hello.
#[derive(Debug)]
struct Live {
    binding: Arc<Binding>,
    hello: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
struct Inner {
    /// Live credentials by the digest of their text.
    live: HashMap<[u8; 32], Live>,
    /// Calls per item, attempt and tool, across the attempt's sessions.
    calls: HashMap<(ItemId, u32, Tool), u32>,
    /// Loops whose recovery has not ended yet ([`Recovering`]).
    recovering: usize,
    /// The items and attempts whose blocking question was handed to the loop.
    fired: HashSet<(ItemId, u32)>,
}

/// The daemon's live agent credentials; cloning shares them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Credentials {
    inner: Arc<Mutex<Inner>>,
}

/// An issued credential. Dropping it revokes the credential.
#[derive(Debug)]
pub(crate) struct Issued {
    token: String,
    digest: [u8; 32],
    hello: Arc<AtomicBool>,
    credentials: Credentials,
}

impl Issued {
    /// The credential's text, for the session's MCP configuration.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// The SHA-256 digest of the credential's text: what the `process` row keeps of it (#8);
    /// the text itself is never stored.
    pub(crate) fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Whether the session's `bosun-mcp` has made its `agent.hello` (the handshake of #64).
    #[allow(dead_code)] // The handshake timeout is #64's.
    pub(crate) fn said_hello(&self) -> bool {
        self.hello.load(Ordering::SeqCst)
    }
}

impl Drop for Issued {
    fn drop(&mut self) {
        self.credentials.lock().live.remove(&self.digest);
    }
}

/// A loop that has not ended its recovery yet: while one is held, an unknown credential is
/// refused as retryable (`RECOVERING`). Dropping it lowers the count.
#[derive(Debug)]
pub(crate) struct Recovering {
    credentials: Credentials,
}

impl Drop for Recovering {
    fn drop(&mut self) {
        let mut inner = self.credentials.lock();
        inner.recovering = inner.recovering.saturating_sub(1);
    }
}

/// The tool a stored call is a call of.
pub(crate) const fn tool_of(kind: &AgentCallKind) -> Tool {
    match kind {
        AgentCallKind::Question { .. } => Tool::Question,
        AgentCallKind::Summary { .. } => Tool::Summary,
        AgentCallKind::Note => Tool::Note,
        AgentCallKind::Commit { .. } => Tool::Commit,
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn unauthorized(message: impl Into<String>) -> ErrorObject {
    ErrorObject::new(code::UNAUTHORIZED, message)
}

impl Credentials {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock leaves nothing half-done in these maps.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Issues a new credential bound to `binding`.
    ///
    /// # Errors
    ///
    /// The OS's random source failed.
    pub(crate) fn issue(&self, binding: Binding) -> Result<Issued, String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| format!("the random source: {e}"))?;
        let mut token = String::from(PREFIX);
        for b in bytes {
            let _ = write!(token, "{b:02x}");
        }
        let digest = digest(&token);
        let hello = Arc::new(AtomicBool::new(false));
        self.lock().live.insert(
            digest,
            Live {
                binding: Arc::new(binding),
                hello: hello.clone(),
            },
        );
        Ok(Issued {
            token,
            digest,
            hello,
            credentials: self.clone(),
        })
    }

    /// Admits again the credential whose digest is `digest`, bound to `binding`: the
    /// credential of a session a previous daemon issued and that went on under its shim (#8,
    /// E10). Its `bosun-mcp` said hello to that daemon, so it counts as having said it. The text
    /// is not known here (only its digest was stored): [`Issued::token`] is empty.
    pub(crate) fn readmit(&self, digest: [u8; 32], binding: Binding) -> Issued {
        let hello = Arc::new(AtomicBool::new(true));
        self.lock().live.insert(
            digest,
            Live {
                binding: Arc::new(binding),
                hello: hello.clone(),
            },
        );
        Issued {
            token: String::new(),
            digest,
            hello,
            credentials: self.clone(),
        }
    }

    /// Raises the count of loops still recovering until the guard is dropped.
    pub(crate) fn recovering(&self) -> Recovering {
        self.lock().recovering += 1;
        Recovering {
            credentials: self.clone(),
        }
    }

    /// Sets the call counts of `item`'s `attempt` to the larger of `counts` (what the store
    /// holds, refused calls included) and what this daemon counted: the caps of a re-attached
    /// session go on from where they were before the restart (#8).
    pub(crate) fn restore_calls(
        &self,
        item: &ItemId,
        attempt: u32,
        counts: impl IntoIterator<Item = (Tool, u32)>,
    ) {
        let mut inner = self.lock();
        for (tool, stored) in counts {
            let n = inner
                .calls
                .entry((item.clone(), attempt, tool))
                .or_insert(0);
            *n = (*n).max(stored);
        }
    }

    /// Whether the blocking question of `item`'s `attempt` is to be handed to the loop: `true`
    /// the first time only.
    fn fire_once(&self, item: &ItemId, attempt: u32) -> bool {
        // Mutant (`mutant_agent_blocking_question_twice`): every blocking question fires.
        bosun_mutant::mutant!("mutant_agent_blocking_question_twice")
            || self.lock().fired.insert((item.clone(), attempt))
    }

    /// The binding of a live `credential` that names `item`; refused otherwise.
    fn admit(
        &self,
        credential: &str,
        item: &str,
    ) -> Result<(Arc<Binding>, Arc<AtomicBool>), ErrorObject> {
        let inner = self.lock();
        let Some(live) = inner.live.get(&digest(credential)) else {
            // Mutant (`mutant_agent_recovering_unauthorized`): the loops still recovering are
            // not looked at.
            if inner.recovering > 0
                && !bosun_mutant::mutant!("mutant_agent_recovering_unauthorized")
            {
                return Err(ErrorObject::new(
                    code::RECOVERING,
                    "the daemon is recovering its sessions and has not admitted this \
                     credential yet: retry the call",
                ));
            }
            return Err(unauthorized(
                "the agent credential is not live (unknown or revoked)",
            ));
        };
        // Mutant `mutant_agent_any_item`: the item the call names is not checked.
        if !bosun_mutant::mutant!("mutant_agent_any_item") && live.binding.item.0 != item {
            return Err(unauthorized(format!(
                "the agent credential is bound to another item than {item:?}"
            )));
        }
        Ok((live.binding.clone(), live.hello.clone()))
    }

    /// Counts a call of `tool` by `binding`'s attempt; `false` when it is over the cap.
    fn count(&self, binding: &Binding, tool: Tool) -> bool {
        let mut inner = self.lock();
        let n = inner
            .calls
            .entry((binding.item.clone(), binding.attempt, tool))
            .or_insert(0);
        *n = n.saturating_add(1);
        // Mutant `mutant_agent_no_rate_cap`: no call is over its cap.
        bosun_mutant::mutant!("mutant_agent_no_rate_cap") || *n <= cap(tool)
    }

    /// Whether a credential bound to `item` is live (tests wait for the spawn with it).
    #[cfg(test)]
    pub(crate) fn live_for(&self, item: &ItemId) -> bool {
        self.lock().live.values().any(|l| l.binding.item == *item)
    }
}

/// The commit HEAD of `repo` resolves to, through the hooks-disabled invoker.
async fn head(repo: PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        bosun_git::Git::new(repo)
            .run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], None)
            .ok()
            .map(|out| out.trim().to_owned())
            .filter(|sha| !sha.is_empty())
    })
    .await
    .ok()
    .flatten()
}

fn now_ms() -> i64 {
    crate::executor::now_ms()
}

/// Records one call of `tool`: a row, refused when over the cap.
async fn record(
    credentials: &Credentials,
    binding: &Binding,
    tool: Tool,
    kind: AgentCallKind,
    body: String,
) -> Result<AgentAck, ErrorObject> {
    let within = credentials.count(binding, tool);
    let head_sha = head(binding.repo.clone()).await;
    let row = Write::AgentCall(AgentCall {
        item: binding.item.clone(),
        attempt: binding.attempt,
        kind,
        body,
        head_sha: head_sha.clone(),
        refused: !within,
        at_ms: now_ms(),
    });
    binding
        .writer
        .write(vec![row])
        .await
        .map_err(|e| ErrorObject::new(code::FAILED, format!("the call is not recorded: {e}")))?;
    if !within {
        return Err(ErrorObject::new(
            code::RATE_CAPPED,
            format!(
                "over the cap of {} calls per attempt; the call is recorded as refused",
                cap(tool)
            ),
        ));
    }
    Ok(AgentAck {
        attempt: binding.attempt,
        head_sha,
    })
}

/// The acknowledgement of a blocking question with `text` that the store already holds for
/// `binding`'s attempt, not refused: a retry of a call whose answer was lost (#8). `None` when
/// there is none, or when the store cannot be read (the question is recorded again).
async fn asked_already(binding: &Binding, text: &str) -> Option<AgentAck> {
    // Mutant (`mutant_agent_blocking_question_twice`): no repeated question is looked for.
    if bosun_mutant::mutant!("mutant_agent_blocking_question_twice") {
        return None;
    }
    let rows = binding.reader.agent_calls(&binding.item).await.ok()?;
    rows.into_iter()
        .find(|row| {
            row.attempt == binding.attempt
                && row.kind == (AgentCallKind::Question { blocking: true })
                && !row.refused
                && row.body == text
        })
        .map(|row| AgentAck {
            attempt: binding.attempt,
            head_sha: row.head_sha,
        })
}

/// The variables that would point git at another repository, index or object store than the
/// bound one: removed from a bound command's environment.
const REDIRECTING_VARS: [&str; 5] = [
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
];

/// How the commit tool's git runs (#299, #308, #311): in `dir`, under the session's environment
/// `env` and nothing of the daemon's, with no hook and no fsmonitor (the null device as
/// `core.hooksPath`, after the session's injected one, so it wins), then `config` as `-c`
/// entries; once the git directory is checked, `bound` to it.
struct ToolGit<'a> {
    dir: &'a Path,
    env: &'a [(OsString, OsString)],
    /// The checked git directory and work tree, as `GIT_DIR` and `GIT_WORK_TREE`: nothing is
    /// found through the checkout's `.git`.
    bound: Option<(PathBuf, PathBuf)>,
    /// `-c` entries (`key=value`), after the hook and fsmonitor ones.
    config: Vec<String>,
    checkout: CheckoutOptions,
}

impl ToolGit<'_> {
    /// Runs `git args`, `stdin` fed to it: its standard output, or an error with what it said.
    fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
        session_git(self, args, stdin, None).map(|out| String::from_utf8_lossy(&out).into_owned())
    }

    /// Restores the index to HEAD and reports why staging or committing failed.
    fn unstage(&self, why: String) -> String {
        match self.run(&["reset", "-q", "--no-refresh"], None) {
            Ok(_) => why,
            Err(e) => format!("{why}; and the index could not be reset: {e}"),
        }
    }
}

/// Runs `git args` as `how` says ([`ToolGit`]); `stdin` is fed to it.
fn session_git(
    how: &ToolGit<'_>,
    args: &[&str],
    stdin: Option<&str>,
    also_ok: Option<i32>,
) -> Result<Vec<u8>, String> {
    let mut command = crate::child::command("git");
    command.current_dir(how.dir).env_clear();
    command.envs(how.env.iter().map(|(name, value)| (name, value)));
    if let Some((git_dir, work_tree)) = &how.bound {
        for name in REDIRECTING_VARS {
            command.env_remove(name);
        }
        command
            .env("GIT_DIR", git_dir)
            .env("GIT_WORK_TREE", work_tree);
    }
    // Mutant (`mutant_agent_commit_runs_checkout_hooks`): the session's hooks stay on, so the
    // injected hooks chain to the repository's own, which the session may have written.
    let hooks_off = !bosun_mutant::mutant!("mutant_agent_commit_runs_checkout_hooks");
    how.checkout.configure(&mut command, hooks_off, true);
    for entry in &how.config {
        command.args(["-c", entry]);
    }
    how.checkout.args(&mut command, args);
    command
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let what = format!("git {}", args.join(" "));
    let mut child = command
        .spawn()
        .map_err(|e| format!("{what} cannot be started: {e}"))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes())
            .map_err(|e| format!("{what}: its input: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{what}: {e}"))?;
    if out.status.success() || (also_ok.is_some() && out.status.code() == also_ok) {
        Ok(out.stdout)
    } else {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = if said.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout)
        } else {
            said
        };
        Err(format!("{what} failed ({}): {}", out.status, said.trim()))
    }
}

/// The value of variable `name` in `env` (the last one; names compared as Windows does,
/// without case).
fn env_value<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(n, _)| n.to_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        .and_then(|(_, value)| value.to_str())
}

/// `path` as one directory for a comparison: canonical when it exists, else as given.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The one line `git rev-parse` printed for one question, as a path in git's spelling.
fn path_line(out: &str) -> PathBuf {
    PathBuf::from(out.trim_end_matches(['\r', '\n']))
}

/// The git directory and the common directory the item's worktree must have (#308, #311),
/// never read from the checkout: the administrative directory recorded when the worktree was
/// made, which must be one of the clone's (`<common>/worktrees/<name>`), and the clone's
/// common directory, read in the clone.
fn own_git_dirs(
    worktree: &OwnWorktree,
    env: &[(OsString, OsString)],
) -> Result<(PathBuf, PathBuf), String> {
    let Some(admin) = &worktree.admin else {
        return Err(
            "the worktree's administrative directory is missing from its row and the clone's records"
                .to_owned()
        );
    };
    let in_clone = ToolGit {
        dir: &worktree.clone,
        env,
        bound: None,
        config: Vec::new(),
        checkout: CheckoutOptions::default(),
    };
    let common = in_clone
        .run(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            None,
        )
        .map_err(|e| format!("the clone's git directory: {e}"))?;
    let common = path_line(&common);
    let worktrees = common.join("worktrees");
    if admin.parent().map(canonical) != Some(canonical(&worktrees)) {
        return Err(format!(
            "the worktree's recorded administrative directory {} is not one of the clone's {}",
            admin.display(),
            worktrees.display()
        ));
    }
    Ok((admin.clone(), common))
}

/// Refuses a checkout whose git directory or common directory is not `own_dir` and
/// `own_common` ([`own_git_dirs`]): a worktree whose `.git` file the session rewrote would have
/// `add` and `commit` land in another repository (#308).
fn check_git_dir(
    checkout: &Path,
    env: &[(OsString, OsString)],
    own_dir: &Path,
    own_common: &Path,
) -> Result<(), String> {
    let in_checkout = ToolGit {
        dir: checkout,
        env,
        bound: None,
        config: Vec::new(),
        checkout: CheckoutOptions::default(),
    };
    let out = in_checkout
        .run(
            &[
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            None,
        )
        .map_err(|e| format!("refused: the checkout's git directory: {e}; nothing was staged"))?;
    let mut lines = out.lines();
    let (Some(dir), Some(common)) = (lines.next(), lines.next()) else {
        return Err(format!(
            "refused: the checkout's git directory is unreadable ({out:?}); nothing was staged"
        ));
    };
    let (dir, common) = (path_line(dir), path_line(common));
    if canonical(&dir) != canonical(own_dir) || canonical(&common) != canonical(own_common) {
        return Err(format!(
            "refused: the checkout's git directory is {} (common {}), not the attempt's own {} \
             (common {}); nothing was staged or committed",
            dir.display(),
            common.display(),
            own_dir.display(),
            own_common.display()
        ));
    }
    Ok(())
}

/// The session's `Item:`, `Run:` and `Session:` trailers, by the rule of the injected
/// `prepare-commit-msg` (`bosun_git::trailer`): none unless the session's environment sets the
/// marker, each only when its value is not empty. The tool's commit runs no hook, so the
/// daemon adds them (#308).
fn session_trailers(env: &[(OsString, OsString)]) -> Vec<(&'static str, String)> {
    if env_value(env, bosun_git::MARKER_VAR).is_none_or(str::is_empty) {
        return Vec::new();
    }
    [
        ("Item", bosun_git::ITEM_VAR),
        ("Run", bosun_git::RUN_VAR),
        ("Session", bosun_git::SESSION_VAR),
    ]
    .into_iter()
    .filter_map(|(key, var)| {
        env_value(env, var)
            .filter(|value| !value.is_empty())
            .map(|value| (key, value.to_owned()))
    })
    .collect()
}

/// The key of trailer line `line` (`Key: value`, git's `trailer.separators=:`: letters, digits
/// and `-`, then optional blanks, then the separator), or `None` when it is not one.
fn trailer_key(line: &str) -> Option<&str> {
    let (key, _) = line.split_once(':')?;
    let token = key.trim_end_matches([' ', '\t']);
    (!token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then_some(token)
}

/// `message` with `trailers` appended the way `git interpret-trailers --where end --if-exists
/// replace --if-missing add` (separator `:`) appends them, computed here so no configured
/// `trailer.<t>.cmd` runs (#311). The message's trailer block is its last paragraph, never its
/// first, when every line of it is a trailer or a continuation (a line starting with a blank),
/// or when it holds a `Signed-off-by: ` or `(cherry picked from commit ` line and at least a
/// quarter of its lines are trailers (git's rule). For each trailer in turn, the last one of the
/// block with its key (compared without case) is removed, and it is added at the end; with no
/// block, the trailers are a new paragraph. The first `---` divider (alone or followed by
/// whitespace) and everything after it remain after the trailers.
fn trailed(message: &str, trailers: &[(&str, String)]) -> String {
    if trailers.is_empty() {
        return message.to_owned();
    }
    let mut divider = 0;
    for line in message.split_inclusive('\n') {
        if line
            .strip_prefix("---")
            .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_whitespace))
        {
            break;
        }
        divider += line.len();
    }
    let body = message[..divider].trim_end();
    let patch = if divider == message.len() {
        ""
    } else {
        // Keep the original blank lines before the divider, after the trailers.
        let start = message[body.len()..divider]
            .find('\n')
            .map_or(divider, |newline| body.len() + newline + 1);
        &message[start..]
    };
    let lines: Vec<&str> = body.lines().map(|l| l.trim_end_matches('\r')).collect();
    // The last paragraph: after the last blank line; the first paragraph is the subject.
    let start = lines
        .iter()
        .rposition(|line| line.trim().is_empty())
        .map(|blank| blank + 1);
    // The block's entries: a line with its continuation lines, and its key when a trailer.
    let mut block: Vec<(Option<String>, String)> = Vec::new();
    // What comes before the block, its blank line included, when there is one.
    let mut head = None;
    if let Some(start) = start {
        let paragraph = &lines[start..];
        let (mut trailer_lines, mut others, mut recognised) = (0usize, 0usize, false);
        for line in paragraph {
            if line.starts_with(' ') || line.starts_with('\t') {
                if block.is_empty() {
                    others += 1;
                    block.push((None, (*line).to_owned()));
                } else if let Some(last) = block.last_mut() {
                    last.1.push('\n');
                    last.1.push_str(line);
                }
                continue;
            }
            if line.starts_with("Signed-off-by: ")
                || line.starts_with("(cherry picked from commit ")
            {
                recognised = true;
            }
            let key = trailer_key(line).map(str::to_owned);
            if key.is_some() {
                trailer_lines += 1;
            } else {
                others += 1;
            }
            block.push((key, (*line).to_owned()));
        }
        if trailer_lines > 0 && (others == 0 || (recognised && trailer_lines * 3 >= others)) {
            head = Some(lines[..start].join("\n"));
        } else {
            block.clear();
        }
    }
    for (key, value) in trailers {
        if let Some(found) = block
            .iter()
            .rposition(|(k, _)| k.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(key)))
        {
            block.remove(found);
        }
        block.push((Some((*key).to_owned()), format!("{key}: {value}")));
    }
    let block: Vec<&str> = block.iter().map(|(_, text)| text.as_str()).collect();
    match head {
        // `head` ends with the block's blank line.
        Some(head) => format!("{head}\n{}\n{patch}", block.join("\n")),
        None if body.is_empty() => format!("\n{}\n{patch}", block.join("\n")),
        None => format!("{body}\n\n{}\n{patch}", block.join("\n")),
    }
}

/// `message` with `trailers` added by `git interpret-trailers`, which runs every configured
/// `trailer.<t>.cmd`: what the tool did before #311, kept for its mutant only.
fn trailed_by_git(
    git: &ToolGit<'_>,
    message: &str,
    trailers: &[(&str, String)],
) -> Result<String, String> {
    if trailers.is_empty() {
        return Ok(message.to_owned());
    }
    let trailers: Vec<String> = trailers
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect();
    let mut args = vec![
        "-c",
        "trailer.separators=:",
        "interpret-trailers",
        "--where",
        "end",
        "--if-exists",
        "replace",
        "--if-missing",
        "add",
    ];
    for trailer in &trailers {
        args.extend(["--trailer", trailer.as_str()]);
    }
    git.run(&args, Some(message))
        .map_err(|e| format!("the trailers: {e}"))
}

/// The `-c` entries that keep every git command of the tool after the check from running a
/// program the configuration names, besides hooks and fsmonitor (#311): no signing, no
/// automatic `gc` or maintenance.
const NO_CONFIGURED_COMMANDS: [&str; 3] = [
    "commit.gpgSign=false",
    "gc.auto=0",
    "maintenance.auto=false",
];

/// Git's NUL-delimited listings emit raw path bytes on Unix and UTF-8 on Windows.
fn listed_path(bytes: &[u8]) -> Result<&Path, String> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt as _;
        Path::new(std::ffi::OsStr::from_bytes(bytes))
    };
    #[cfg(not(unix))]
    let path =
        Path::new(std::str::from_utf8(bytes).map_err(|_| "git listed a path that is not UTF-8")?);
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(format!("git listed an invalid path {}", path.display()));
    }
    Ok(path)
}

/// Paths and metadata from a NUL-delimited index or tree listing.
fn listed_entries(listing: &[u8]) -> impl Iterator<Item = Result<(&Path, &[u8]), String>> {
    listing
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let tab = entry
                .iter()
                .position(|&b| b == b'\t')
                .ok_or("git listed an unrecognised tree or index entry")?;
            let path = listed_path(&entry[tab + 1..])?;
            Ok((path, &entry[..tab]))
        })
}

/// Re-read the index after add, looking for gitlinks absent from HEAD or pointing elsewhere.
fn staged_new_gitlinks(git: &ToolGit<'_>) -> Result<BTreeSet<PathBuf>, String> {
    let index = session_git(git, &["ls-files", "--stage", "-z"], None, None)?;
    let mut staged = BTreeSet::new();
    for entry in listed_entries(&index) {
        let (path, meta) = entry?;
        if let Some(gitlink) = meta.strip_prefix(b"160000 ") {
            let oid = gitlink.split(|&b| b == b' ').next().unwrap_or_default();
            staged.insert((path, oid));
        }
    }
    if staged.is_empty() {
        return Ok(BTreeSet::new());
    }
    let tree = session_git(git, &["ls-tree", "-r", "-z", "HEAD"], None, None)?;
    for entry in listed_entries(&tree) {
        let (path, meta) = entry?;
        if let Some(oid) = meta.strip_prefix(b"160000 commit ") {
            staged.remove(&(path, oid));
        }
    }
    Ok(staged
        .into_iter()
        .map(|(path, _)| path.to_owned())
        .collect())
}

/// The gitlinks in the index and nested `.git` entries reachable by `add -A`. Without
/// `--directory`, git lists untracked repositories with a final slash and recurses into
/// ordinary untracked directories, respecting its ignore rules. Also check the parents of
/// files git lists: git can descend into a directory it already tracks or one with a
/// malformed `.git` entry.
fn nested_repositories(git: &ToolGit<'_>) -> Result<BTreeSet<PathBuf>, String> {
    let index = session_git(git, &["ls-files", "--stage", "-z"], None, None)?;
    let untracked = session_git(
        git,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        None,
        None,
    )?;
    let mut nested = BTreeSet::new();
    let mut parents = BTreeSet::new();
    for entry in listed_entries(&index) {
        let (path, meta) = entry?;
        if meta.starts_with(b"160000 ") {
            nested.insert(path.to_owned());
        }
        parents.extend(
            path.ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty()),
        );
    }
    for entry in untracked
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
    {
        if let Some(repo) = entry.strip_suffix(b"/") {
            nested.insert(listed_path(repo)?.to_owned());
        }
        let path = listed_path(entry)?;
        parents.extend(
            path.ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty()),
        );
    }
    // Parents sort before their children. Skip tracked paths replaced by a symlink or file.
    let mut absent = HashSet::new();
    for parent in parents {
        if parent.ancestors().skip(1).any(|p| absent.contains(p)) {
            continue;
        }
        let dir = git.dir.join(parent);
        let metadata = |path: &Path| match std::fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        };
        if !metadata(&dir)?.is_some_and(|m| m.is_dir()) {
            absent.insert(parent);
        } else if metadata(&dir.join(".git"))?.is_some() {
            nested.insert(parent.to_owned());
        }
    }
    Ok(nested)
}

/// Test seams of the commit tool.
#[cfg(test)]
pub(crate) mod seam {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// An action run once by the tool's commit in a checkout.
    type Action = Box<dyn FnOnce() + Send>;

    type Actions = Mutex<Vec<(PathBuf, Action)>>;

    static AFTER_CHECK: Actions = Mutex::new(Vec::new());
    static BEFORE_ADD: Actions = Mutex::new(Vec::new());

    /// Runs `action` once, right after the tool's next check of `checkout`'s git directory and
    /// before anything is staged: what a process the session left could do in between.
    pub(crate) fn after_check(checkout: &Path, action: impl FnOnce() + Send + 'static) {
        AFTER_CHECK
            .lock()
            .unwrap()
            .push((checkout.to_owned(), Box::new(action)));
    }

    /// Runs the actions registered for `checkout` (compared as canonical paths: the checkout
    /// may not exist yet when an action is registered).
    pub(super) fn checked(checkout: &Path) {
        run(&AFTER_CHECK, checkout);
    }

    /// Runs the action once after the nested repository check, just before staging.
    pub(crate) fn before_add(checkout: &Path, action: impl FnOnce() + Send + 'static) {
        BEFORE_ADD
            .lock()
            .unwrap()
            .push((checkout.to_owned(), Box::new(action)));
    }

    pub(super) fn adding(checkout: &Path) {
        run(&BEFORE_ADD, checkout);
    }

    fn run(pending: &Actions, checkout: &Path) {
        let checkout = super::canonical(checkout);
        let actions: Vec<Action> = {
            let mut all = pending.lock().unwrap();
            let (mine, rest): (Vec<_>, Vec<_>) = all
                .drain(..)
                .partition(|(path, _)| super::canonical(path) == checkout);
            *all = rest;
            mine.into_iter().map(|(_, action)| action).collect()
        };
        for action in actions {
            action();
        }
    }
}

/// Checks `binding`'s git directory against `worktree`'s recorded one ([`check_git_dir`]), then
/// returns how every later command of the tool runs: bound to the checked directories, with
/// every filter driver off and, when `commands_off`, no signing or other configured command
/// (#311).
fn checked_git<'a>(
    binding: &'a Binding,
    worktree: &OwnWorktree,
    env: &'a [(OsString, OsString)],
    commands_off: bool,
) -> Result<ToolGit<'a>, String> {
    let (own_dir, own_common) = own_git_dirs(worktree, env)
        .map_err(|e| format!("refused: {e}; nothing was staged or committed"))?;
    let dir = binding.checkout.as_path();
    // Mutant (`mutant_agent_commit_any_gitdir`): the checkout's git directory is not checked.
    if !bosun_mutant::mutant!("mutant_agent_commit_any_gitdir") {
        check_git_dir(dir, env, &own_dir, &own_common)?;
    }
    #[cfg(test)]
    seam::checked(dir);
    // Mutant (`mutant_agent_commit_rediscovers_gitdir`): the commands after the check find the
    // repository again through the checkout's `.git`.
    let bound = (!bosun_mutant::mutant!("mutant_agent_commit_rediscovers_gitdir"))
        .then(|| (own_dir, binding.checkout.clone()));
    let mut git = ToolGit {
        dir,
        env,
        bound,
        config: if commands_off {
            NO_CONFIGURED_COMMANDS.map(str::to_owned).to_vec()
        } else {
            Vec::new()
        },
        checkout: CheckoutOptions::default(),
    };
    // Mutant (`mutant_agent_commit_runs_filters`): staging runs the configured filter drivers.
    if !bosun_mutant::mutant!("mutant_agent_commit_runs_filters") {
        let keys = session_git(&git, bosun_git::FILTER_KEYS, None, Some(1))
            .map_err(|e| format!("the filter drivers: {e}"))?;
        git.checkout
            .disable_filters(&keys)
            .map_err(|e| format!("refused: {e} for the commit; nothing was staged or committed"))?;
    }
    Ok(git)
}

/// Stages the worktree, refusing nested repositories found before or during staging.
fn stage_for_commit(git: &ToolGit<'_>) -> Result<(), String> {
    // Mutant (`mutant_agent_commit_nested_repo`): staging can enter a nested repository.
    if !bosun_mutant::mutant!("mutant_agent_commit_nested_repo") {
        let nested = nested_repositories(git).map_err(|e| {
            format!("refused: cannot check for nested repositories: {e}; nothing was staged")
        })?;
        if !nested.is_empty() {
            let paths: Vec<_> = nested
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            return Err(format!(
                "refused: nested repositories and gitlinks are not supported ({}); \
                 nothing was staged or committed",
                paths.join(", ")
            ));
        }
    }
    #[cfg(test)]
    seam::adding(git.dir);
    git.run(&["add", "-A"], None).map_err(|e| git.unstage(e))?;
    // Mutant (`mutant_agent_commit_no_restage_check`): a gitlink formed after the first
    // check can be committed.
    if !bosun_mutant::mutant!("mutant_agent_commit_no_restage_check") {
        let gitlinks = staged_new_gitlinks(git)
            .map_err(|e| git.unstage(format!("the staged gitlinks could not be checked: {e}")))?;
        if !gitlinks.is_empty() {
            let paths: Vec<_> = gitlinks
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            return Err(git.unstage(format!(
                "refused: nested repositories and gitlinks are not supported ({}); \
                 nothing was committed",
                paths.join(", ")
            )));
        }
    }
    Ok(())
}

/// Commits everything changed in `binding`'s worktree with `message`, for the session (#299):
/// after the git directory is checked, `git add -A`, then `git commit --no-verify -F -` of the
/// message with the session's trailers, every command under the session's environment, with
/// no hook (#308), no configured command and bound to the checked git directory (#311).
/// Nothing is committed (and nothing is left staged) when the session has no worktree, the git
/// directory is not the attempt's, nothing is staged or a staged path is protected and not in
/// the snapshot's `allow-protected`; the error says why. The new commit's sha.
fn commit_for(binding: &Binding, message: &str) -> Result<String, String> {
    let Some(worktree) = &binding.worktree else {
        return Err(format!(
            "refused: the session has no worktree of its own (it runs in the repository's \
             checkout {}, not in worktree mode), and the commit tool commits only in an item's \
             worktree; nothing was committed",
            binding.checkout.display()
        ));
    };
    let Some(env) = binding.commit_env.get() else {
        return Err(
            "the session's git environment is unavailable: nothing was committed".to_owned(),
        );
    };
    if message.trim().is_empty() {
        return Err("the commit message is empty: nothing was committed".to_owned());
    }
    // Mutant (`mutant_agent_commit_without_hooks`): the session's trailer values are left out,
    // so the commit carries no trailer.
    let without_values = bosun_mutant::mutant!("mutant_agent_commit_without_hooks");
    let env: Vec<(OsString, OsString)> = env
        .iter()
        .filter(|(name, _)| {
            !without_values
                || !name
                    .to_str()
                    .is_some_and(|n| n.to_ascii_uppercase().starts_with("BOSUN_"))
        })
        .cloned()
        .collect();
    let env = env.as_slice();
    // Mutant (`mutant_agent_commit_runs_config_commands`): signing and the trailers' commands
    // are left to the configuration.
    let commands_off = !bosun_mutant::mutant!("mutant_agent_commit_runs_config_commands");
    let git = checked_git(binding, worktree, env, commands_off)?;
    stage_for_commit(&git)?;
    let unstage = |why| git.unstage(why);
    let staged = git
        .run(
            &[
                "diff",
                "--cached",
                "-z",
                "--name-only",
                "--no-renames",
                "--",
            ],
            None,
        )
        .map_err(|e| unstage(format!("the staged paths: {e}")))?;
    if staged.split('\0').all(str::is_empty) {
        return Err("nothing to commit: the working tree has no change".to_owned());
    }
    // Mutant (`mutant_agent_commit_protected`): the staged paths are not checked.
    if !bosun_mutant::mutant!("mutant_agent_commit_protected") {
        let protected = bosun_git::protected_among(
            staged.split('\0'),
            |path| binding.policy.protects(path),
            &binding.allow_protected,
        );
        if !protected.is_empty() {
            return Err(unstage(format!(
                "refused: the change touches protected paths the task does not allow: {}; \
                 nothing was committed and nothing is left staged",
                protected.join(", ")
            )));
        }
    }
    let trailers = session_trailers(env);
    let message = if commands_off {
        trailed(message, &trailers)
    } else {
        trailed_by_git(&git, message, &trailers)
            .map_err(|e| unstage(format!("nothing was committed: {e}")))?
    };
    let mut commit = vec!["commit", "-q", "--no-verify"];
    if commands_off {
        commit.push("--no-gpg-sign");
    }
    commit.extend(["-F", "-"]);
    git.run(&commit, Some(&message))
        .map_err(|e| unstage(format!("nothing was committed: {e}")))?;
    git.run(&["rev-parse", "--verify", "HEAD^{commit}"], None)
        .map(|sha| sha.trim().to_owned())
        .map_err(|e| format!("committed, but HEAD cannot be read: {e}"))
}

/// `agent.commit`: one at a time per session, counted against the cap, recorded with the
/// commit made (or none).
async fn commit(
    credentials: &Credentials,
    binding: &Arc<Binding>,
    message: String,
) -> Result<AgentCommitResult, ErrorObject> {
    let _one = binding.commit_lock.lock().await;
    let within = credentials.count(binding, Tool::Commit);
    let head_sha = head(binding.repo.clone()).await;
    let made = if within {
        let (binding, message) = (binding.clone(), message.clone());
        tokio::task::spawn_blocking(move || commit_for(&binding, &message))
            .await
            .unwrap_or_else(|e| Err(format!("the commit did not finish: {e}")))
    } else {
        Err(format!(
            "over the cap of {} calls per attempt; the call is recorded as refused",
            cap(Tool::Commit)
        ))
    };
    let row = Write::AgentCall(AgentCall {
        item: binding.item.clone(),
        attempt: binding.attempt,
        kind: AgentCallKind::Commit {
            sha: made.as_ref().ok().cloned(),
        },
        body: message,
        head_sha,
        refused: !within,
        at_ms: now_ms(),
    });
    let recorded = binding.writer.write(vec![row]).await;
    match made {
        Ok(sha) => {
            if let Err(e) = recorded {
                return Err(ErrorObject::new(
                    code::FAILED,
                    format!("committed {sha}, but the call is not recorded: {e}"),
                ));
            }
            Ok(AgentCommitResult {
                attempt: binding.attempt,
                sha,
            })
        }
        Err(why) if !within => Err(ErrorObject::new(code::RATE_CAPPED, why)),
        Err(why) => Err(ErrorObject::new(code::FAILED, why)),
    }
}

/// The credential and item of `agent.*` params, before they are parsed in full.
fn credential_of(p: &Value) -> Result<(&str, &str), ErrorObject> {
    let field = |name| {
        p.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| unauthorized(format!("an agent.* call carries its `{name}`")))
    };
    Ok((field("credential")?, field("item")?))
}

/// Answers one `agent.*` method.
pub(crate) async fn dispatch(
    credentials: &Credentials,
    name: &str,
    p: Value,
) -> Result<Value, ErrorObject> {
    let (binding, hello) = {
        let (credential, item) = credential_of(&p)?;
        credentials.admit(credential, item)?
    };
    match name {
        method::AgentHello::NAME => {
            call::<method::AgentHello, _, _>(p, |_| async {
                hello.store(true, Ordering::SeqCst);
                Ok(AgentHelloResult {
                    api_version: API_VERSION,
                    identity: binding.identity.clone(),
                    item: binding.item.to_string(),
                    attempt: binding.attempt,
                    session: binding.session.clone(),
                })
            })
            .await
        }
        method::AgentAskQuestion::NAME => {
            call::<method::AgentAskQuestion, _, _>(p, |p: AskQuestionParams| async move {
                let blocking = p.blocking;
                let repeated = if blocking {
                    asked_already(&binding, &p.text).await
                } else {
                    None
                };
                let ack = match repeated {
                    Some(ack) => ack,
                    None => {
                        record(
                            credentials,
                            &binding,
                            Tool::Question,
                            AgentCallKind::Question { blocking },
                            p.text,
                        )
                        .await?
                    }
                };
                if blocking && credentials.fire_once(&binding.item, binding.attempt) {
                    (binding.on_blocking)();
                }
                Ok(ack)
            })
            .await
        }
        method::AgentSubmitSummary::NAME => {
            call::<method::AgentSubmitSummary, _, _>(p, |p: SubmitSummaryParams| async move {
                let kind = AgentCallKind::Summary {
                    decisions: p.decisions,
                    followups: p.followups,
                };
                record(credentials, &binding, Tool::Summary, kind, p.body).await
            })
            .await
        }
        method::AgentNote::NAME => {
            call::<method::AgentNote, _, _>(p, |p: NoteParams| async move {
                record(
                    credentials,
                    &binding,
                    Tool::Note,
                    AgentCallKind::Note,
                    p.text,
                )
                .await
            })
            .await
        }
        method::AgentCommit::NAME => {
            call::<method::AgentCommit, _, _>(p, |p: AgentCommitParams| async move {
                commit(credentials, &binding, p.message).await
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    async fn note(credentials: &Credentials) -> i32 {
        dispatch(
            credentials,
            method::AgentNote::NAME,
            json!({"credential": "bosun-agent-00", "item": "demo#1", "text": "x"}),
        )
        .await
        .unwrap_err()
        .code
    }

    #[tokio::test]
    async fn an_unknown_credential_is_retryable_only_while_a_loop_recovers() {
        let credentials = Credentials::default();
        assert_eq!(note(&credentials).await, code::UNAUTHORIZED);
        let first = credentials.recovering();
        assert_eq!(note(&credentials).await, code::RECOVERING);
        let second = credentials.recovering();
        drop(first);
        assert_eq!(note(&credentials).await, code::RECOVERING);
        drop(second);
        assert_eq!(note(&credentials).await, code::UNAUTHORIZED);
    }

    fn session(item: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Item", item.to_owned()),
            ("Run", "a1s1".to_owned()),
            ("Session", "s-1".to_owned()),
        ]
    }

    /// The tool's trailers in Rust (#311) as `git interpret-trailers --where end --if-exists
    /// replace --if-missing add` puts them: a new paragraph after a message without trailers,
    /// a subject alone included; appended to the message's trailer block; a trailer of the
    /// same key (any case) replaced; a last paragraph that is not a trailer block left alone.
    #[test]
    fn the_trailers_are_appended_as_interpret_trailers_appends_them() {
        let ours = "Item: demo#1\nRun: a1s1\nSession: s-1\n";
        assert_eq!(
            trailed("Add a.txt", &session("demo#1")),
            format!("Add a.txt\n\n{ours}")
        );
        assert_eq!(
            trailed("Add a.txt\n\nThe body.\n\n\n", &session("demo#1")),
            format!("Add a.txt\n\nThe body.\n\n{ours}")
        );
        assert_eq!(
            trailed(
                "Add a.txt\n\nCo-authored-by: A <a@example.com>",
                &session("demo#1")
            ),
            format!("Add a.txt\n\nCo-authored-by: A <a@example.com>\n{ours}")
        );
        assert_eq!(
            trailed(
                "Add a.txt\n\nitem: other#9\nSee-also: x\n  continued",
                &session("demo#1")
            ),
            format!("Add a.txt\n\nSee-also: x\n  continued\n{ours}")
        );
        // A body paragraph with a colon in prose is no trailer block.
        assert_eq!(
            trailed(
                "Add a.txt\n\nNote: this is prose.\nAnd more.",
                &session("demo#1")
            ),
            format!("Add a.txt\n\nNote: this is prose.\nAnd more.\n\n{ours}")
        );
        // A subject that looks like a trailer is still the subject.
        assert_eq!(
            trailed("Fix: the build", &session("demo#1")),
            format!("Fix: the build\n\n{ours}")
        );
        // No values (the marker unset): the message as given.
        assert_eq!(trailed("Add a.txt", &[]), "Add a.txt");
    }

    /// Git adds trailers before the first patch divider, preserving the patch and its space.
    #[test]
    fn trailers_follow_git_around_a_divider() {
        let ours = "Item: demo#1\nRun: a1s1\nSession: s-1\n";
        let message = "Subject\n\nBody.\n---\nItem: in the patch\n";
        assert_eq!(
            trailed(message, &session("demo#1")),
            format!("Subject\n\nBody.\n\n{ours}---\nItem: in the patch\n")
        );
        let message = "Subject\n\nItem: old\nSee-also: x\n\n--- notes\nPatch.\n";
        assert_eq!(
            trailed(message, &session("demo#1")),
            format!("Subject\n\nSee-also: x\n{ours}\n--- notes\nPatch.\n")
        );
        let message = "Subject\n\n---part of the message\n";
        assert_eq!(
            trailed(message, &session("demo#1")),
            format!("{message}\n{ours}")
        );
    }

    #[test]
    fn a_final_divider_without_a_newline_is_text() {
        assert_eq!(
            trailed("---", &session("demo#1")),
            "---\n\nItem: demo#1\nRun: a1s1\nSession: s-1\n"
        );
    }

    /// The trailers are the session's values, only with the marker set and only non-empty.
    #[test]
    fn the_session_trailers_come_from_its_environment() {
        let env = |pairs: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            pairs
                .iter()
                .map(|(n, v)| (OsString::from(n), OsString::from(v)))
                .collect()
        };
        let values = [
            (bosun_git::ITEM_VAR, "demo#1"),
            (bosun_git::RUN_VAR, ""),
            (bosun_git::SESSION_VAR, "s-1"),
        ];
        assert_eq!(session_trailers(&env(&values)), []);
        let mut marked = values.to_vec();
        marked.push((bosun_git::MARKER_VAR, "1"));
        assert_eq!(
            session_trailers(&env(&marked)),
            [("Item", "demo#1".to_owned()), ("Session", "s-1".to_owned())]
        );
    }
}
