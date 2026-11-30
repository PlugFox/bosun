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
//! The daemon commits as the session would have: in the attempt's own checkout (the worktree
//! in worktree mode), under the session's own git environment (the identity's agent
//! environment and the trailer values). Every git command of the tool (the check of the git
//! directory, `add`, the staged listing, the protected check, `reset`, `commit` and the read
//! of the new HEAD) runs under that one environment and nothing of the daemon's, so all of
//! them resolve the same repository, index and configuration.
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
//!   writes `Item:`, `Run:` and `Session:` into the message with the same `git
//!   interpret-trailers` rule the injected `prepare-commit-msg` applies (`--where end
//!   --if-exists replace`), from the session's values, so the commit carries what a commit the
//!   session made would. What a repository's `pre-commit` would have checked is enforced for a
//!   sandboxed agent by the verdict and the guards before it, not by the hook.
//! - **Only the attempt's own repository.** Before anything is staged, the checkout's `git
//!   rev-parse --absolute-git-dir` and `--git-common-dir` must be the attempt's: the clone's
//!   git directory (the daemon's clone in worktree mode, the repository's checkout else), read
//!   in the clone, and in worktree mode the clone's administrative directory of this worktree
//!   (`<common>/worktrees/<name>`, the one whose `gitdir` file names the worktree's `.git`),
//!   read from the clone, never from the checkout. A worktree whose `.git` file the session
//!   rewrote to name another repository is refused with both paths, nothing staged.
//!
//! It stages everything (`git add -A`); nothing staged is an error; a staged path the
//! repository protects and the snapshot's `allow-protected` does not list refuses the commit,
//! naming the paths, and is unstaged (`git reset -q`), so nothing is committed or left staged.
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

use std::collections::{HashMap, HashSet};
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
    /// The daemon's clone the worktree is made off, in worktree mode: where `agent.commit`
    /// reads the git directories the checkout must have. `None` when the checkout is the
    /// repository's own (`repo`).
    pub(crate) clone: Option<PathBuf>,
    /// The session's git environment, for `agent.commit`; unset (the call is refused) until the
    /// session has one, and for a session re-attached after a daemon restart.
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

/// Runs `git args` in `dir` for the session's commit (#299, #308): under the session's
/// environment `env` and nothing of the daemon's, with no hook and no fsmonitor (the null
/// device as `core.hooksPath`, after the session's injected one, so it wins). `stdin` is fed
/// to it.
fn session_git(
    dir: &Path,
    env: &[(OsString, OsString)],
    args: &[&str],
    stdin: Option<&str>,
) -> Result<String, String> {
    let mut command = crate::child::command("git");
    command.current_dir(dir).env_clear();
    command.envs(env.iter().map(|(name, value)| (name, value)));
    // Mutant (`mutant_agent_commit_runs_checkout_hooks`): the session's hooks stay on, so the
    // injected hooks chain to the repository's own, which the session may have written.
    if !bosun_mutant::mutant!("mutant_agent_commit_runs_checkout_hooks") {
        command.args(["-c", &format!("core.hooksPath={}", bosun_git::NO_HOOKS)]);
    }
    command
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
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
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

/// The git directory and the common directory `binding`'s checkout must have (#308), read
/// from the clone, never from the checkout: the clone's git directory, and in worktree mode
/// the clone's administrative directory of this worktree (`<common>/worktrees/<name>`, the
/// one whose `gitdir` file names the worktree's `.git`).
fn own_git_dirs(
    binding: &Binding,
    env: &[(OsString, OsString)],
) -> Result<(PathBuf, PathBuf), String> {
    let clone = binding.clone.as_deref().unwrap_or(&binding.repo);
    let common = session_git(
        clone,
        env,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        None,
    )
    .map_err(|e| format!("the clone's git directory: {e}"))?;
    let common = path_line(&common);
    if binding.clone.is_none() {
        return Ok((common.clone(), common));
    }
    let dot_git = canonical(&binding.checkout.join(".git"));
    let worktrees = common.join("worktrees");
    let entries = std::fs::read_dir(&worktrees)
        .map_err(|e| format!("the clone's worktrees {}: {e}", worktrees.display()))?;
    for entry in entries.flatten() {
        let admin = entry.path();
        let Ok(named) = std::fs::read_to_string(admin.join("gitdir")) else {
            continue;
        };
        // A relative `gitdir` (`worktree.useRelativePaths`) is relative to the directory.
        if canonical(&admin.join(named.trim_end_matches(['\r', '\n']))) == dot_git {
            return Ok((admin, common));
        }
    }
    Err(format!(
        "the clone {} has no worktree at {}",
        clone.display(),
        binding.checkout.display()
    ))
}

/// Refuses a checkout whose git directory or common directory is not the attempt's own
/// ([`own_git_dirs`]): a worktree whose `.git` file the session rewrote would have `add` and
/// `commit` land in another repository (#308).
fn check_git_dir(binding: &Binding, env: &[(OsString, OsString)]) -> Result<(), String> {
    let (own_dir, own_common) = own_git_dirs(binding, env)
        .map_err(|e| format!("refused: {e}; nothing was staged or committed"))?;
    let out = session_git(
        &binding.checkout,
        env,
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
    if canonical(&dir) != canonical(&own_dir) || canonical(&common) != canonical(&own_common) {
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

/// `message` with the session's `Item:`, `Run:` and `Session:` trailers, added by the rule of
/// the injected `prepare-commit-msg` (`bosun_git::trailer`): only when the session's
/// environment sets the marker, each value only when it is not empty, at the end, replacing a
/// trailer of the same key. The tool's commit runs no hook, so the daemon adds them (#308).
fn with_trailers(
    dir: &Path,
    env: &[(OsString, OsString)],
    message: &str,
) -> Result<String, String> {
    if env_value(env, bosun_git::MARKER_VAR).is_none_or(str::is_empty) {
        return Ok(message.to_owned());
    }
    let trailers: Vec<String> = [
        ("Item", bosun_git::ITEM_VAR),
        ("Run", bosun_git::RUN_VAR),
        ("Session", bosun_git::SESSION_VAR),
    ]
    .into_iter()
    .filter_map(|(key, var)| {
        env_value(env, var)
            .filter(|value| !value.is_empty())
            .map(|value| format!("{key}: {value}"))
    })
    .collect();
    if trailers.is_empty() {
        return Ok(message.to_owned());
    }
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
    session_git(dir, env, &args, Some(message)).map_err(|e| format!("the trailers: {e}"))
}

/// Commits everything changed in `binding`'s checkout with `message`, for the session (#299):
/// after the git directory is checked, `git add -A`, then `git commit --no-verify -F -` of the
/// message with the session's trailers, every command under the session's environment and
/// with no hook (#308). Nothing is committed (and nothing is left staged) when the git
/// directory is not the attempt's, nothing is staged or a staged path is protected and not in
/// the snapshot's `allow-protected`; the error says why. The new commit's sha.
fn commit_for(binding: &Binding, message: &str) -> Result<String, String> {
    let Some(env) = binding.commit_env.get() else {
        return Err(
            "the session's git environment is not known to this daemon (a session re-attached \
             after a restart): nothing was committed"
                .to_owned(),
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
    // Mutant (`mutant_agent_commit_any_gitdir`): the checkout's git directory is not checked.
    if !bosun_mutant::mutant!("mutant_agent_commit_any_gitdir") {
        check_git_dir(binding, env)?;
    }
    let dir = binding.checkout.as_path();
    let unstage = |why: String| -> String {
        match session_git(dir, env, &["reset", "-q"], None) {
            Ok(_) => why,
            Err(e) => format!("{why}; and the index could not be reset: {e}"),
        }
    };
    session_git(dir, env, &["add", "-A"], None).map_err(unstage)?;
    let staged = session_git(
        dir,
        env,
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
    let message = with_trailers(dir, env, message)
        .map_err(|e| unstage(format!("nothing was committed: {e}")))?;
    session_git(
        dir,
        env,
        &["commit", "-q", "--no-verify", "-F", "-"],
        Some(&message),
    )
    .map_err(|e| unstage(format!("nothing was committed: {e}")))?;
    session_git(dir, env, &["rev-parse", "--verify", "HEAD^{commit}"], None)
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
}
