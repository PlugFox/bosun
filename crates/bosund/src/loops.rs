//! The repositories' loops (#62, #10): one per repository with a queue, a local file (#62),
//! a Projects v2 board (#99), or the identity's own board (#300).
//!
//! A loop is started from what its identity serves: the repository's board in
//! [`Served::repos`] (the one the API reads and writes, #111, never built again), the
//! identity's store and events, and the daemon's parts every loop shares ([`Kit`]): one
//! [`executor::Live`] per daemon, so no loop's process sweep kills another loop's tree (#2),
//! the lease manager, the credentials, the control and the blockers.
//!
//! The start at boot ([`Loops::start_all`]) and a later start of one repository go through the
//! same [`Loops::start`], so a loop started later is built as one started at boot.
//!
//! # The reload (#10)
//!
//! [`Loops::run`] follows the configuration: a repository added under an identity the daemon
//! serves is served at the reload as at a start ([`steps`]): admitted when the operator
//! token's file is outside its checkout ([`admit`]), registered in the identity's store by
//! name and for attribution, its board built and put in the identity's [`RepoSet`], scanned
//! for commits once, and its loop started. A repository added at the path of one still served
//! (a rename: its store row is the served one's, #132) waits until that one is gone. An
//! identity added on reload waits for the next daemon start.
//!
//! A repository removed from the configuration claims nothing new, and its item in flight
//! goes to Needs you; its loop then stops once nothing of it is in flight and its board writes
//! are sent, or after [`REMOVED_GRACE_MS`] ([`may_end`]). Every loop's task reports its end to
//! the registry, which then stops serving a repository no longer configured ([`Step::Drop`]):
//! out of its identity's set, the commit scan, the blockers and the baseline. Its items and
//! history stay in the store, and are its own again if it is configured again later.
//!
//! [`RepoSet`]: crate::repo_set::RepoSet

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bosun_client::Endpoint;
use bosun_config::{Config, Repo};
use bosun_proc::{NativeSpawner, SystemPower};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config_watch::Baseline;
use crate::executor;
use crate::state::{Served, State};

/// How often a repository's loop polls its board and wakes a parked item.
pub(crate) const LOOP_POLL: Duration = Duration::from_secs(2);

/// Finds the runners once at daemon startup, for both the loops and the API.
pub(crate) fn find_runners() -> executor::provider::Runners {
    executor::provider::Runners {
        codex: bosun_config::tools::find_program("codex", std::env::var_os("PATH").as_deref()),
        ..executor::provider::Runners::default()
    }
}

/// How long (ms) a removed repository's loop waits for its board writes before it stops
/// anyway (#10): the board may be down, or the kill switch holds the writes (#67). The rows
/// left wait in the store and go out if the repository is configured again.
pub(crate) const REMOVED_GRACE_MS: i64 = 600_000;

/// Whether the loop of a repository missing from the configuration since `gone_since_ms`
/// (`None`: still configured) may stop at `now_ms`: nothing of it is in flight, and no board
/// write of it is pending (`pending_writes`) or [`REMOVED_GRACE_MS`] has passed since it went.
pub(crate) fn may_end(
    gone_since_ms: Option<i64>,
    in_flight: bool,
    pending_writes: usize,
    now_ms: i64,
) -> bool {
    // Mutant (`mutant_reload_removed_loop_runs_on`): the loop never stops.
    if bosun_mutant::mutant!("mutant_reload_removed_loop_runs_on") {
        return false;
    }
    let Some(since) = gone_since_ms else {
        return false;
    };
    // Mutant (`mutant_reload_removed_outbox_dropped`): the pending writes are not looked at.
    let sent = pending_writes == 0 || bosun_mutant::mutant!("mutant_reload_removed_outbox_dropped");
    !in_flight && (sent || now_ms.saturating_sub(since) >= REMOVED_GRACE_MS)
}

/// Builds the options and the dependencies of one repository's loop.
pub(crate) trait Make: Send + Sync {
    /// The options and dependencies of the loop of repository `name` of `served`'s identity,
    /// reading and writing `board`.
    fn parts(
        &self,
        name: &str,
        served: &Served,
        board: &executor::board::Board,
    ) -> (executor::Options, executor::Deps);
}

/// The daemon's [`Make`]: what every loop shares, computed once.
#[derive(Debug, Clone)]
pub(crate) struct Kit {
    /// The agent CLI, `claude` on `PATH`.
    agent: Option<PathBuf>,
    runners: executor::provider::Runners,
    mcp: PathBuf,
    shim: PathBuf,
    daemon_id: String,
    endpoint: Endpoint,
    /// The daemon's own directory (the operator token's and the lease journal's).
    daemon_dir: PathBuf,
    leases: Arc<crate::leases::Leases>,
    /// The trees of every loop, which no loop's process sweep kills (#2): one per daemon.
    pub(crate) live: Arc<executor::Live>,
    credentials: crate::agent::Credentials,
    control: crate::control::Control,
    blockers: Arc<crate::blockers::Blockers>,
}

impl Kit {
    /// The parts of the daemon listening at `endpoint`, whose directory is `daemon_dir`, over
    /// `state`.
    pub(crate) fn new(state: &State, endpoint: &Endpoint, daemon_dir: &Path) -> Self {
        Self {
            agent: bosun_config::tools::find_program("claude", std::env::var_os("PATH").as_deref()),
            runners: state.runners.clone(),
            mcp: executor::find_mcp(),
            shim: executor::find_shim(),
            daemon_id: daemon_id(),
            endpoint: endpoint.clone(),
            daemon_dir: daemon_dir.to_owned(),
            leases: state.leases.clone(),
            live: Arc::new(executor::Live::default()),
            credentials: state.credentials.clone(),
            control: state.control.clone(),
            blockers: state.blockers.clone(),
        }
    }
}

impl Make for Kit {
    fn parts(
        &self,
        name: &str,
        served: &Served,
        board: &executor::board::Board,
    ) -> (executor::Options, executor::Deps) {
        // A Projects v2 board is connected at the loop's first poll (#99) and polled at the
        // backend's active pace rather than the local file's, backing off while idle (#106).
        let (idle_backoff, poll) = if board.idle_backoff {
            (true, bosun_queue::projects_v2::ACTIVE)
        } else {
            (false, LOOP_POLL)
        };
        let work_dir = served
            .database
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("bosun-work")
            .join(&served.name);
        let options = executor::Options {
            repo: name.to_owned(),
            daemon_id: self.daemon_id.clone(),
            agent: self.agent.clone(),
            runners: self.runners.clone(),
            work_dir,
            poll,
            idle_backoff,
            recheck: Duration::from_mins(1),
            question_grace: executor::QUESTION_GRACE,
            pr_poll: executor::PR_POLL,
            mcp: self.mcp.clone(),
            commit_tool: executor::DAEMON_COMMIT_TOOL
                .iter()
                .map(|&p| p.to_owned())
                .collect(),
            shim: self.shim.clone(),
            daemon_dir: self.daemon_dir.clone(),
            endpoint: self.endpoint.clone(),
            handshake: executor::HANDSHAKE,
            boot: Some(served.boot),
            watch_every: executor::WATCH_EVERY,
            #[cfg(test)]
            failpoint: None,
            #[cfg(test)]
            before_agent_command: None,
        };
        // Mutant (`mutant_loops_live_per_repo`): each loop gets a set of its own.
        let live = if bosun_mutant::mutant!("mutant_loops_live_per_repo") {
            Arc::new(executor::Live::default())
        } else {
            self.live.clone()
        };
        let deps = executor::Deps {
            reader: served.store.reader().clone(),
            writer: served.store.writer().clone(),
            events: served.events.clone(),
            queue: board.queue.clone(),
            visibility: board.visibility.clone(),
            spawner: Arc::new(NativeSpawner),
            sessions: Arc::new(executor::ThroughShim),
            power: Arc::new(SystemPower),
            #[cfg(not(any(test, feature = "synthetic-smoke")))]
            logins: Arc::new(executor::GhLogins),
            #[cfg(any(test, feature = "synthetic-smoke"))]
            logins: crate::synthetic_smoke::logins(),
            credentials: self.credentials.clone(),
            clock: Arc::new(executor::SystemClock::new()),
            alive: Arc::new(bosun_proc::is_running),
            control: self.control.clone(),
            leases: self.leases.clone(),
            blockers: self.blockers.clone(),
            live,
            free_space: Arc::new(executor::Disk),
            forge: Arc::new(executor::GhForge),
            timings: Arc::default(),
        };
        (options, deps)
    }
}

/// This daemon's id on boards: host and OS user, as claim markers need it stable (#61).
fn daemon_id() -> String {
    let var = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| std::env::var(n).ok())
            .unwrap_or_else(|| "unknown".to_owned())
    };
    let raw = format!(
        "{}/{}",
        var(&["COMPUTERNAME", "HOSTNAME"]),
        var(&["USERNAME", "USER"])
    );
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_./".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(100)
        .collect()
}

/// What a loop was started with: the fields of its repository that only a start reads
/// (`config_watch::restart_only`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Started {
    pub(crate) identity: String,
    pub(crate) queue: Option<bosun_config::Queue>,
    pub(crate) path: PathBuf,
    /// The canonical key of `path`: what its store row is found by (#132).
    pub(crate) key: String,
}

impl Started {
    /// What `repo`'s loop starts with.
    pub(crate) fn of(repo: &Repo) -> Self {
        Self {
            identity: repo.identity.clone(),
            queue: repo.queue.clone(),
            path: repo.path.clone(),
            key: repo.key.clone(),
        }
    }
}

/// What a reload does with one repository of the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Serve the repository of this name.
    Add(String),
    /// The repository `name` is at the path of `behind`, still served: it waits for it to go.
    Wait { name: String, behind: String },
    /// Stop serving the repository of this name: it left the configuration and its loop
    /// ended (or it never had one).
    Drop(String),
}

/// The steps of a reload to `now`, by name, given the identities the daemon serves (`served`),
/// the repositories it lists (`listed`) and those whose loops run (`running`). First, a listed
/// repository missing from `now` whose loop does not run is dropped. Then a repository of
/// `now` not listed, of a served identity, is added, unless a listed one of another name, not
/// dropped, has its key (a rename at the same path), which it waits for. A listed repository
/// still configured gives no step: its changes wait for the next start
/// (`config_watch::restart_only`); so does one of an identity not served.
pub(crate) fn steps(
    now: &Config,
    served: &BTreeSet<String>,
    listed: &BTreeMap<String, Started>,
    running: &BTreeSet<String>,
) -> Vec<Step> {
    // Mutant (`mutant_reload_removed_stays_listed`): nothing is dropped.
    let dropped: BTreeSet<&String> = if bosun_mutant::mutant!("mutant_reload_removed_stays_listed")
    {
        BTreeSet::new()
    } else {
        listed
            .keys()
            .filter(|name| !now.repos.contains_key(*name) && !running.contains(*name))
            .collect()
    };
    let mut steps: Vec<Step> = dropped.iter().map(|n| Step::Drop((*n).clone())).collect();
    for (name, repo) in &now.repos {
        if listed.contains_key(name) {
            continue;
        }
        // Mutant (`mutant_reload_add_unserved_identity`): the identity is not looked at.
        if !served.contains(&repo.identity)
            && !bosun_mutant::mutant!("mutant_reload_add_unserved_identity")
        {
            continue;
        }
        let behind = listed
            .iter()
            .find(|(other, started)| {
                *other != name && started.key == repo.key && !dropped.contains(other)
            })
            .map(|(other, _)| other.clone());
        match behind {
            // Mutant (`mutant_reload_add_beside_running`): a rename runs beside the old loop.
            Some(behind) if !bosun_mutant::mutant!("mutant_reload_add_beside_running") => {
                steps.push(Step::Wait {
                    name: name.clone(),
                    behind,
                });
            }
            // Mutant (`mutant_reload_add_not_started`): nothing is added.
            _ if bosun_mutant::mutant!("mutant_reload_add_not_started") => {}
            _ => steps.push(Step::Add(name.clone())),
        }
    }
    steps
}

/// Whether `repo` may be served while the operator token is at `operator_file`: the check the
/// daemon's start makes of every checkout (`control::issue`), for this one.
pub(crate) fn admit(operator_file: &Path, repo: &Repo) -> Result<(), String> {
    // Mutant (`mutant_reload_add_token_inside`): every checkout is admitted.
    if bosun_mutant::mutant!("mutant_reload_add_token_inside") {
        return Ok(());
    }
    crate::control::outside_checkouts(operator_file, &[repo.path.as_path()])
}

/// Starts a loop from its options, dependencies and the configuration in force; its task says
/// why the loop ended.
pub(crate) type Spawn = Box<
    dyn Fn(
            executor::Options,
            executor::Deps,
            watch::Receiver<Arc<Config>>,
            Arc<executor::workspace::Registry>,
        ) -> JoinHandle<executor::End>
        + Send
        + Sync,
>;

/// The loops that run, by repository name.
pub(crate) struct Loops {
    make: Arc<dyn Make>,
    /// The configuration in force; each loop gets a receiver of its own.
    config: watch::Receiver<Arc<Config>>,
    spawn: Spawn,
    running: BTreeMap<String, (Started, JoinHandle<()>)>,
    /// Every repository in an identity's set, with a loop or not, as it was served.
    listed: BTreeMap<String, Started>,
    /// The last refusal logged of each repository not served, so each is logged once until
    /// its text changes.
    said: BTreeMap<String, String>,
    /// Each loop's task sends its repository's name here when its loop ends, for any reason,
    /// with why it ended.
    ended_tx: mpsc::UnboundedSender<(String, executor::End)>,
    ended: mpsc::UnboundedReceiver<(String, executor::End)>,
}

impl std::fmt::Debug for Loops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loops")
            .field("running", &self.names())
            .finish_non_exhaustive()
    }
}

impl Loops {
    /// The loops of the daemon, built by `make`, run as tasks.
    pub(crate) fn new(make: Arc<dyn Make>, config: watch::Receiver<Arc<Config>>) -> Self {
        Self::with_spawn(
            make,
            config,
            Box::new(|options, deps, config, worktrees| {
                tokio::spawn(
                    executor::Loop::with_worktrees(options, deps, config, worktrees).run_to_end(),
                )
            }),
        )
    }

    /// As [`Loops::new`], with `spawn` starting each loop.
    pub(crate) fn with_spawn(
        make: Arc<dyn Make>,
        config: watch::Receiver<Arc<Config>>,
        spawn: Spawn,
    ) -> Self {
        let (ended_tx, ended) = mpsc::unbounded_channel();
        Self {
            make,
            config,
            spawn,
            running: BTreeMap::new(),
            listed: BTreeMap::new(),
            said: BTreeMap::new(),
            ended_tx,
            ended,
        }
    }

    /// Starts the loop of repository `name` (configured as `repo`) of `served`'s identity, on
    /// the board `served` serves for it: whether a loop started. A repository without a queue
    /// has no loop; one whose board this version cannot read logs why.
    pub(crate) fn start(&mut self, name: &str, repo: &Repo, served: &Served) -> bool {
        let board = match served.repos.snapshot().boards.get(name) {
            // Mutant (`mutant_loops_board_rebuilt`): the loop builds a board of its own.
            Some(Ok(_)) if bosun_mutant::mutant!("mutant_loops_board_rebuilt") => {
                match executor::board::Board::of(
                    &self.config.borrow(),
                    name,
                    repo,
                    Some((served.store.reader(), served.store.writer())),
                ) {
                    Ok(board) => board,
                    Err(_) => return false,
                }
            }
            Some(Ok(board)) => board.clone(),
            Some(Err(e)) if repo.queue.is_some() => {
                crate::log::log!("bosund: repository {name}: {e}; its loop does not run");
                return false;
            }
            _ => return false,
        };
        let (options, deps) = self.make.parts(name, served, &board);
        crate::log::log!("bosund: repository {name}: the loop runs");
        let inner = (self.spawn)(
            options,
            deps,
            self.config.clone(),
            served.start_worktrees(name),
        );
        let (ended, ended_name) = (self.ended_tx.clone(), name.to_owned());
        let handle = tokio::spawn(async move {
            // Ended, aborted or panicked: the loop runs no more.
            let end = inner.await.unwrap_or(executor::End::Other);
            let _ = ended.send((ended_name, end));
        });
        self.running
            .insert(name.to_owned(), (Started::of(repo), handle));
        true
    }

    /// Starts the loop of every repository of `config`, in order, whose identity `state`
    /// serves.
    pub(crate) fn start_all(&mut self, config: &Config, state: &State) {
        for (name, repo) in &config.repos {
            if let Some(served) = state.identities.get(&repo.identity) {
                self.listed.insert(name.clone(), Started::of(repo));
                self.start(name, repo, served);
            }
        }
    }

    /// Follows the configuration on `config` until its sender is gone, then waits for every
    /// loop to end: at each change, and at each loop's end, serves each repository added under
    /// an identity of `state` and stops serving each removed one whose loop ended ([`steps`]).
    /// A loop that ended because its repository was removed starts again when the repository
    /// is configured again by then ([`Loops::restart`]).
    /// `baseline` is the configuration as served, which a repository served here joins and a
    /// dropped one leaves; `operator_file` is the operator token's file.
    pub(crate) async fn run(
        mut self,
        state: Arc<State>,
        mut config: watch::Receiver<Arc<Config>>,
        baseline: Baseline,
        operator_file: PathBuf,
    ) {
        let served: BTreeSet<String> = state.identities.keys().cloned().collect();
        let mut ended = None;
        loop {
            tokio::select! {
                changed = config.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                Some((name, end)) = self.ended.recv() => {
                    self.running.remove(&name);
                    ended = Some((name, end));
                }
            }
            let now = config.borrow_and_update().clone();
            // Mutant (`mutant_loops_readded_not_restarted`): an end for removal is handled as
            // any other end, and a repository configured again meanwhile stays without a loop.
            if let Some((name, executor::End::Removed)) = ended.take()
                && !bosun_mutant::mutant!("mutant_loops_readded_not_restarted")
            {
                self.restart(&state, &now, &name);
            }
            let running: BTreeSet<String> = self.running.keys().cloned().collect();
            for step in steps(&now, &served, &self.listed, &running) {
                match step {
                    Step::Drop(name) => self.drop_repo(&state, &name, &baseline),
                    Step::Wait { name, behind } => {
                        let line = format!(
                            "bosund: repository {name} is added at the path of {behind}, which \
                             is still served: it is served once {behind} is gone"
                        );
                        self.say(&name, line);
                    }
                    Step::Add(name) => {
                        let repo = &now.repos[&name];
                        self.add(&state, &name, repo, &baseline, &operator_file)
                            .await;
                    }
                }
            }
        }
        self.join().await;
    }

    /// Stops serving the repository `name`, removed from the configuration, whose loop ended:
    /// out of its identity's set (status, queue, lint, heat), its commit scan, the blockers,
    /// the registry's lists and `baseline`. Its items and history stay in the store.
    fn drop_repo(&mut self, state: &State, name: &str, baseline: &Baseline) {
        if let Some(started) = self.listed.remove(name)
            && let Some(served) = state.identities.get(&started.identity)
        {
            served.repos.remove(name);
            served.commits.forget(name);
        }
        state.blockers.forget(name);
        self.said.remove(name);
        baseline.unserve(name);
        crate::log::log!(
            "bosund: repository {name} is no longer served; its items and history stay in the \
             store"
        );
    }

    /// Starts the loop of the repository `name` again, which ended because it was removed from
    /// the configuration, when `now` configures it again under the identity it is listed in: a
    /// listed repository still configured gives no [`Step`], so nothing else would serve it.
    fn restart(&mut self, state: &State, now: &Config, name: &str) {
        let Some(repo) = now.repos.get(name) else {
            return;
        };
        if self
            .listed
            .get(name)
            .is_none_or(|started| started.identity != repo.identity)
        {
            return;
        }
        let Some(served) = state.identities.get(&repo.identity) else {
            return;
        };
        crate::log::log!("bosund: repository {name} is configured again: its loop runs");
        self.start(name, repo, served);
    }

    /// Logs `line` of the repository `name` unless it is the last one logged of it.
    fn say(&mut self, name: &str, line: String) {
        if self.said.get(name) != Some(&line) {
            crate::log::log!("{line}");
            self.said.insert(name.to_owned(), line);
        }
    }

    /// Serves the repository `name`, configured now as `repo`, which a reload added under an
    /// identity of `state`: as a start does, against the configuration as served
    /// (`baseline`). A refusal is logged once and leaves it unlisted: the next reload tries
    /// again.
    async fn add(
        &mut self,
        state: &State,
        name: &str,
        repo: &Repo,
        baseline: &Baseline,
        operator_file: &Path,
    ) {
        let Some(served) = state.identities.get(&repo.identity) else {
            return;
        };
        if let Err(e) = admit(operator_file, repo) {
            self.say(
                name,
                format!(
                    "bosund: repository {name}: {e}; it is not served (and the daemon would not \
                     start with it)"
                ),
            );
            return;
        }
        let mut that = Config::clone(&baseline.get());
        that.repos.insert(name.to_owned(), repo.clone());
        let registered = async {
            let moves = crate::state::register_named(&served.store, &that, &repo.identity).await?;
            // The row that attributes a session's working directory to the checkout, as
            // `Ingest::register_repos` writes at start.
            served
                .store
                .writer()
                .write(vec![bosun_store::Write::Repo(bosun_store::Repo {
                    name: None,
                    path: repo.path.display().to_string(),
                    remote: None,
                    default_branch: None,
                })])
                .await?;
            Ok::<_, bosun_store::Error>(moves)
        };
        match registered.await {
            Ok(moves) => {
                for line in moves {
                    crate::log::log!("{line}");
                }
            }
            Err(e) => {
                self.say(
                    name,
                    format!(
                        "bosund: repository {name}: the store refused it: {e}; it is not served"
                    ),
                );
                return;
            }
        }
        // The identities as served, not as edited: an identity's edit waits for a restart.
        let board = executor::board::Board::of(
            &that,
            name,
            repo,
            Some((served.store.reader(), served.store.writer())),
        );
        served.repos.insert(name, repo.clone(), board);
        let commits = served.commits.clone();
        let scanned = name.to_owned();
        tokio::spawn(async move { commits.scan(&scanned).await });
        self.said.remove(name);
        crate::log::log!(
            "bosund: repository {name} is added to identity {}",
            repo.identity
        );
        self.start(name, repo, served);
        self.listed.insert(name.to_owned(), Started::of(repo));
        baseline.serve(name, repo);
    }

    /// The names of the repositories whose loops run.
    pub(crate) fn names(&self) -> Vec<String> {
        self.running.keys().cloned().collect()
    }

    /// Waits for every loop to end (at shutdown, once the configuration's sender is gone).
    pub(crate) async fn join(self) {
        for (_, (_, handle)) in self.running {
            let _ = handle.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::sync::Mutex;

    use bosun_config::SystemProbe;

    use super::*;

    /// What one call of [`Make::parts`] built.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Call {
        name: String,
        repo: String,
        work_dir: PathBuf,
        poll: Duration,
        idle_backoff: bool,
        boot: Option<u32>,
        /// The address of the loop's `Live` set.
        live: usize,
        /// The address of the loop's board backend.
        queue: usize,
    }

    /// The address `arc` points at: what two loops share when they share it.
    fn addr<T: ?Sized>(arc: &Arc<T>) -> usize {
        Arc::as_ptr(arc).cast::<()>().addr()
    }

    /// The daemon's [`Kit`], keeping what each loop is built with.
    struct Recording {
        kit: Kit,
        calls: Mutex<Vec<Call>>,
    }

    impl Recording {
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Make for Recording {
        fn parts(
            &self,
            name: &str,
            served: &Served,
            board: &executor::board::Board,
        ) -> (executor::Options, executor::Deps) {
            let (options, deps) = self.kit.parts(name, served, board);
            self.calls.lock().unwrap().push(Call {
                name: name.to_owned(),
                repo: options.repo.clone(),
                work_dir: options.work_dir.clone(),
                poll: options.poll,
                idle_backoff: options.idle_backoff,
                boot: options.boot,
                live: addr(&deps.live),
                queue: addr(&deps.queue),
            });
            (options, deps)
        }
    }

    /// A spawn that starts nothing: a task that never ends.
    fn pending() -> Spawn {
        Box::new(|_, _, _, _| tokio::spawn(std::future::pending()))
    }

    /// Identity `test` with `demo` and `beta` (local-file queues, a board file each) and
    /// `bare` (no queue), opened; the daemon's kit over it.
    struct World {
        dir: tempfile::TempDir,
        config: Config,
        state: State,
        kit: Kit,
        tx: watch::Sender<Arc<Config>>,
    }

    impl World {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            for sub in ["claude/projects", "db", "demo", "beta", "bare"] {
                std::fs::create_dir_all(root.join(sub)).unwrap();
            }
            let mut text = format!(
                "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
                 github_login = 'synthetic-login'\n\n",
                root.join("claude").display(),
                root.join("db").join("bosun.db").display(),
            );
            for name in ["demo", "beta"] {
                writeln!(
                    text,
                    "[repo.{name}]\npath = '{}'\nidentity = 'test'\n\
                     queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n",
                    root.join(name).display(),
                    root.join(format!("{name}.board.toml")).display(),
                )
                .unwrap();
            }
            writeln!(
                text,
                "[repo.bare]\npath = '{}'\nidentity = 'test'\n",
                root.join("bare").display(),
            )
            .unwrap();
            let path = root.join("config.toml");
            std::fs::write(&path, text).unwrap();
            let config = bosun_config::load(&path, &SystemProbe::new()).unwrap();
            let identities =
                crate::state::open(&config, "loops-epoch", crate::events::Options::default())
                    .await
                    .map_err(|(_, e)| e)
                    .unwrap();
            let state = State {
                started_ms: 0,
                runners: executor::provider::Runners::default(),
                identities,
                credentials: crate::agent::Credentials::default(),
                control: crate::control::Control::default(),
                leases: Arc::new(crate::leases::Leases::none()),
                gh: PathBuf::from("gh"),
                blockers: Arc::default(),
            };
            let kit = Kit::new(&state, &Endpoint::new("bosun-test-loops"), root);
            let (tx, _) = watch::channel(Arc::new(config.clone()));
            Self {
                dir,
                config,
                state,
                kit,
                tx,
            }
        }

        /// Loops over the kit, recorded, that start nothing.
        fn loops(&self) -> (Loops, Arc<Recording>) {
            let recording = Arc::new(Recording {
                kit: self.kit.clone(),
                calls: Mutex::default(),
            });
            let make: Arc<dyn Make> = recording.clone();
            (
                Loops::with_spawn(make, self.tx.subscribe(), pending()),
                recording,
            )
        }

        fn served(&self) -> &Served {
            &self.state.identities["test"]
        }

        /// What a loop of `name` must be built with.
        fn expected(&self, name: &str) -> Call {
            let snapshot = self.served().repos.snapshot();
            let board = snapshot.boards[name].as_ref().unwrap();
            Call {
                name: name.to_owned(),
                repo: name.to_owned(),
                work_dir: self.dir.path().join("db").join("bosun-work").join("test"),
                poll: Duration::from_secs(2),
                idle_backoff: false,
                boot: Some(self.served().boot),
                live: addr(&self.kit.live),
                queue: addr(&board.queue),
            }
        }

        async fn close(self) {
            crate::state::shut_down(self.state.identities).await;
        }
    }

    /// #2, #111, #10: every loop started at boot shares the daemon's one `Live` set and reads
    /// the board the API serves; a repository without a queue has no loop.
    #[tokio::test]
    async fn every_loop_at_start_shares_one_live_set_and_the_board_the_api_serves() {
        let world = World::new().await;
        let (mut loops, recording) = world.loops();
        loops.start_all(&world.config, &world.state);
        assert_eq!(loops.names(), ["beta", "demo"]);
        let calls = recording.calls();
        // `config.repos` is in name order: `bare` (no loop), `beta`, `demo`.
        assert_eq!(calls, [world.expected("beta"), world.expected("demo")]);
        assert_eq!(calls[0].live, calls[1].live);
        assert_ne!(calls[0].queue, calls[1].queue);
        drop(loops);
        world.close().await;
    }

    /// #311: the options the daemon builds a loop with offer the `commit` tool to Codex's
    /// sessions, and to no other provider's: the scenes set the set themselves, so only this
    /// test sees an empty or wider set in [`Kit::parts`].
    #[tokio::test]
    async fn the_daemon_offers_the_commit_tool_to_codex_only() {
        let world = World::new().await;
        let snapshot = world.served().repos.snapshot();
        let board = snapshot.boards["demo"].as_ref().unwrap();
        let (options, deps) = world.kit.parts("demo", world.served(), board);
        assert_eq!(
            options.commit_tool,
            BTreeSet::from([executor::provider::CODEX.to_owned()])
        );
        assert!(!options.commit_tool.contains("claude"));
        drop((options, deps, snapshot));
        world.close().await;
    }

    /// #10: a loop started on its own, as the reload will start one, is built as the same
    /// loop started at boot, in the same `Live` set; a repository without a queue starts none.
    #[tokio::test]
    async fn a_loop_started_alone_is_built_as_one_started_at_boot() {
        let world = World::new().await;
        let (mut at_boot, booted) = world.loops();
        at_boot.start_all(&world.config, &world.state);
        let demo_at_boot = booted
            .calls()
            .into_iter()
            .find(|c| c.name == "demo")
            .unwrap();

        let (mut alone, recording) = world.loops();
        let served = world.served();
        assert!(alone.start("demo", &world.config.repos["demo"], served));
        assert_eq!(recording.calls(), std::slice::from_ref(&demo_at_boot));
        assert_eq!(demo_at_boot, world.expected("demo"));
        assert!(!alone.start("bare", &world.config.repos["bare"], served));
        assert_eq!(recording.calls().len(), 1);
        assert_eq!(alone.names(), ["demo"]);
        drop((at_boot, alone));
        world.close().await;
    }

    /// #10: a loop that ended because its repository was removed starts again when the
    /// configuration the registry reads at its end lists the repository again (as the fake
    /// spawns of `every_loop_at_start_shares_one_live_set_and_the_board_the_api_serves`: `demo`'s
    /// first loop returns "removed" at once); `demo` stays listed. `beta`'s loop, which returns
    /// any other end, is spawned once.
    #[tokio::test]
    async fn a_repository_configured_again_while_its_loop_ends_is_served_again() {
        let world = World::new().await;
        let recording = Arc::new(Recording {
            kit: world.kit.clone(),
            calls: Mutex::default(),
        });
        let make: Arc<dyn Make> = recording.clone();
        let spawned = Arc::new(Mutex::new(BTreeSet::<String>::new()));
        let spawn: Spawn = Box::new(move |options, _, _, _| {
            let first = spawned.lock().unwrap().insert(options.repo.clone());
            match (options.repo.as_str(), first) {
                ("demo", true) => tokio::spawn(async { executor::End::Removed }),
                ("beta", true) => tokio::spawn(async { executor::End::Other }),
                _ => tokio::spawn(std::future::pending()),
            }
        });
        let mut loops = Loops::with_spawn(make, world.tx.subscribe(), spawn);
        loops.start_all(&world.config, &world.state);
        let World {
            dir,
            config,
            state,
            kit: _kit,
            tx,
        } = world;
        let state = Arc::new(state);
        let task = tokio::spawn(loops.run(
            state.clone(),
            tx.subscribe(),
            Baseline::new(config),
            dir.path().join("bosun.token"),
        ));
        let spawns = |name: &str| recording.calls().iter().filter(|c| c.name == name).count();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while spawns("demo") < 2 && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Room for a wrong second spawn of `beta`.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!((spawns("demo"), spawns("beta")), (2, 1));
        assert!(
            state.identities["test"]
                .repos
                .snapshot()
                .boards
                .contains_key("demo")
        );
        task.abort();
        let _ = task.await;
        drop(tx);
        let state = Arc::try_unwrap(state).unwrap_or_else(|_| panic!("the state is shared"));
        crate::state::shut_down(state.identities).await;
    }

    /// Identity `test` (and identity `other`, of its own directories) and `repos`: name,
    /// directory under `dir`, identity, board file; each directory made.
    fn configured(dir: &Path, repos: &[(&str, &str, &str, &str)]) -> Config {
        let mut text = String::new();
        for identity in ["test", "other"] {
            let (claude, db) = (format!("claude-{identity}"), format!("db-{identity}"));
            for sub in [&claude, &db] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            writeln!(
                text,
                "[identity.{identity}]\nclaude_config_dir = '{}'\ndatabase = '{}'\n",
                dir.join(claude).display(),
                dir.join(db).join("bosun.db").display(),
            )
            .unwrap();
        }
        for (name, sub, identity, board) in repos {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            writeln!(
                text,
                "[repo.{name}]\npath = '{}'\nidentity = '{identity}'\n\
                 queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n",
                dir.join(sub).display(),
                dir.join(board).display(),
            )
            .unwrap();
        }
        bosun_config::parse(&text, &SystemProbe::new()).unwrap()
    }

    /// The repositories of `config` named `names`, as listed.
    fn listed(config: &Config, names: &[&str]) -> BTreeMap<String, Started> {
        names
            .iter()
            .map(|n| ((*n).to_owned(), Started::of(&config.repos[*n])))
            .collect()
    }

    /// #10: a reload adds a repository of an identity the daemon serves, and only that one: a
    /// repository of an identity added since the start has no store to be served by, and a
    /// listed one's change waits for the next start.
    #[test]
    fn the_reload_adds_only_repositories_of_a_served_identity() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let before = configured(d, &[("demo", "repo", "test", "demo.toml")]);
        let listed = listed(&before, &["demo"]);
        let served: BTreeSet<String> = ["test".to_owned()].into();
        let running: BTreeSet<String> = ["demo".to_owned()].into();
        let added = [Step::Add("beta".to_owned())];
        let now = configured(
            d,
            &[
                ("demo", "repo", "test", "demo.toml"),
                ("beta", "beta", "test", "beta.toml"),
                ("gamma", "gamma", "other", "gamma.toml"),
            ],
        );
        assert_eq!(steps(&now, &served, &listed, &running), added);
        let changed = configured(
            d,
            &[
                ("demo", "repo", "test", "other-board.toml"),
                ("beta", "beta", "test", "beta.toml"),
                ("gamma", "gamma", "other", "gamma.toml"),
            ],
        );
        assert_ne!(changed.repos["demo"].queue, before.repos["demo"].queue);
        assert_eq!(steps(&changed, &served, &listed, &running), added);
    }

    /// #10, #132: a repository added at the path of a listed one of another name (a rename)
    /// waits for it, since its store row is that one's; at another path it is added.
    #[test]
    fn a_repository_added_at_the_path_of_a_served_one_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let before = configured(d, &[("demo", "repo", "test", "demo.toml")]);
        let listed = listed(&before, &["demo"]);
        let served: BTreeSet<String> = ["test".to_owned()].into();
        let running: BTreeSet<String> = ["demo".to_owned()].into();
        let renamed = configured(d, &[("alpha", "repo", "test", "demo.toml")]);
        assert_eq!(
            steps(&renamed, &served, &listed, &running),
            [Step::Wait {
                name: "alpha".to_owned(),
                behind: "demo".to_owned(),
            }],
        );
        let elsewhere = configured(d, &[("alpha", "alpha", "test", "demo.toml")]);
        assert_eq!(
            steps(&elsewhere, &served, &listed, &running),
            [Step::Add("alpha".to_owned())]
        );
    }

    /// #10: a removed repository's loop stops only when the repository is gone, nothing of it
    /// is in flight, and its board writes are sent or the grace has passed.
    #[test]
    fn a_removed_repository_s_loop_ends_once_nothing_of_it_is_in_flight_or_waits_to_be_sent() {
        let t = 1_700_000_000_000;
        assert!(!may_end(None, false, 0, t), "still configured");
        assert!(!may_end(Some(t), true, 0, t), "an item in flight");
        assert!(
            !may_end(Some(t), false, 2, t + REMOVED_GRACE_MS - 1),
            "board writes wait to be sent"
        );
        assert!(
            may_end(Some(t), false, 2, t + REMOVED_GRACE_MS),
            "the grace passed"
        );
        assert!(
            may_end(Some(t), false, 0, t),
            "nothing in flight or pending"
        );
    }

    /// #10: a listed repository missing from the configuration is dropped once its loop ended
    /// (or it never had one); a rename at the same path waits for the old loop, then is a drop
    /// and an addition.
    #[test]
    fn a_removed_repository_leaves_the_served_set_once_its_loop_ended() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let served: BTreeSet<String> = ["test".to_owned()].into();
        let before = configured(
            d,
            &[
                ("demo", "repo", "test", "demo.toml"),
                ("bare", "bare", "test", "bare.toml"),
            ],
        );
        let both = listed(&before, &["demo", "bare"]);
        let none = configured(d, &[]);
        let demo: BTreeSet<String> = ["demo".to_owned()].into();
        assert_eq!(
            steps(&none, &served, &both, &demo),
            [Step::Drop("bare".to_owned())]
        );
        assert_eq!(
            steps(&none, &served, &both, &BTreeSet::new()),
            [Step::Drop("bare".to_owned()), Step::Drop("demo".to_owned())]
        );

        let listed = listed(&before, &["demo"]);
        let renamed = configured(d, &[("alpha", "repo", "test", "demo.toml")]);
        assert_eq!(
            steps(&renamed, &served, &listed, &demo),
            [Step::Wait {
                name: "alpha".to_owned(),
                behind: "demo".to_owned(),
            }],
        );
        assert_eq!(
            steps(&renamed, &served, &listed, &BTreeSet::new()),
            [Step::Drop("demo".to_owned()), Step::Add("alpha".to_owned())]
        );
    }

    /// #67, #10: a repository whose checkout holds the operator token's file is not admitted,
    /// as the daemon would not start with it; one outside is.
    #[test]
    fn an_added_repository_holding_the_operator_token_is_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let config = configured(d, &[("demo", "checkout", "test", "demo.toml")]);
        let repo = &config.repos["demo"];
        let inside = d.join("checkout").join("sub").join("bosun.token");
        let refused = admit(&inside, repo);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("is inside the checkout")),
            "{refused:?}"
        );
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(admit(&elsewhere.path().join("bosun.token"), repo), Ok(()));
    }
}
