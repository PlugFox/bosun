//! What the daemon serves: one store, one ingest and one event stream per identity (#2, rule
//! 4), and the start-up and shutdown around them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{EventBody, Wide};
use bosun_client::framing;
use bosun_client::{Endpoint, Stream};
use bosun_config::{Budget, Config, Repo, SystemProbe};
use bosun_ingest::{Handle, Ingest, Options as IngestOptions, Report, claude};
use bosun_proc::{NativeSpawner, SystemPower};
use bosun_store::{Options as StoreOptions, Store};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::agent::Credentials;
use crate::api::{self, Answer};
use crate::commits::Commits;
use crate::config_watch;
use crate::control::{self, Control};
use crate::events::{self, Batch, Events, Subscriber};
use crate::executor;
use crate::leases::Leases;
use crate::listen::{self, ClaimError, Listener};

/// How often the ingest's counters are compared for `ingest_progress` and `ingest_pass`.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// The most events written to a subscriber in one batch.
const BATCH: usize = 256;

/// How often a repository's loop polls its board and wakes a parked item.
const LOOP_POLL: Duration = Duration::from_secs(2);

/// One identity: its own store, its own ingest and its own event stream.
#[derive(Debug)]
pub(crate) struct Served {
    pub(crate) name: String,
    pub(crate) database: PathBuf,
    pub(crate) transcripts: PathBuf,
    /// The repositories bound to this identity, by name.
    pub(crate) repos: Vec<(String, Repo)>,
    /// The board of each of [`Served::repos`], built once and shared by its loop and the API
    /// (#111); the error says why a repository has none this version reads.
    pub(crate) boards: BTreeMap<String, Result<executor::board::Board, String>>,
    /// The logins whose card text the snapshot inlines (`author_allowlist`), lowercased: what
    /// `queue.get` needs to tell an edit waiting for the next claim (#70).
    pub(crate) author_allowlist: Vec<String>,
    /// The names of `[resource.<name>]` as read at start (#8): what the lint of a repository
    /// in worktree mode admits in `needs`.
    pub(crate) resources: std::collections::BTreeSet<String>,
    /// The identity's presets (#9) as read at start: what `queue.lint` and `queue.get` check a
    /// card's labels against. A change takes effect at the next daemon start.
    pub(crate) presets: BTreeMap<String, bosun_config::Preset>,
    pub(crate) store: Store,
    pub(crate) ingest: Handle,
    /// The commit reader of the repositories.
    pub(crate) commits: Commits,
    /// Its timer task; aborted at shutdown.
    pub(crate) commit_task: JoinHandle<()>,
    /// Heat's evaluations of the repositories (#11 D): `heat.evaluate` and the daily timer.
    pub(crate) heat: crate::heat::Heat,
    /// The daily timer of heat's evaluations; aborted at shutdown.
    pub(crate) heat_task: JoinHandle<()>,
    /// The identity's events; the loop (#62) publishes here too.
    pub(crate) events: Events,
    /// This start's number in the identity's store: what crash recovery (#68) runs under.
    pub(crate) boot: u32,
    /// `[budget]` as in force: `tokens.pace` reads its reference from it (#74). Replaced by
    /// each valid edit of the configuration ([`follow_budget`]).
    pub(crate) budget: std::sync::Mutex<Budget>,
    /// The identity's notification channels' credential store (#9): the OS's, one in memory
    /// in tests; and the drainer of its notification outbox.
    pub(crate) notify: crate::notify::Handle,
}

impl Served {
    /// The names of [`Served::presets`].
    pub(crate) fn preset_names(&self) -> std::collections::BTreeSet<String> {
        self.presets.keys().cloned().collect()
    }

    /// `[budget]` as in force now.
    pub(crate) fn budget(&self) -> Budget {
        self.budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Keeps every identity's [`Served::budget`] on the configuration in force, until the
/// configuration's sender is dropped.
async fn follow_budget(state: Arc<State>, mut config: watch::Receiver<Arc<Config>>) {
    while config.changed().await.is_ok() {
        let budget = config.borrow_and_update().budget.clone();
        for served in state.identities.values() {
            *served
                .budget
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = budget.clone();
        }
    }
}

/// Everything a request can reach.
#[derive(Debug)]
pub(crate) struct State {
    pub(crate) started_ms: i64,
    pub(crate) identities: BTreeMap<String, Served>,
    /// The live agent credentials of every identity's sessions (#63).
    pub(crate) credentials: Credentials,
    /// Pauses, the kill switch, the daily cap and the operator token (#67).
    pub(crate) control: Control,
    /// The lease manager every loop shares (#8), which `lease.*` reaches too.
    pub(crate) leases: Arc<Leases>,
    /// The Ready cards waiting on an open blocker, set by every loop (#5).
    pub(crate) blockers: Arc<crate::blockers::Blockers>,
    /// The program the daemon runs as `gh` for `doctor.probe`: `gh`, found on its `PATH`; a
    /// stand-in in tests.
    pub(crate) gh: PathBuf,
}

impl State {
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            started_ms: 0,
            identities: BTreeMap::new(),
            credentials: Credentials::default(),
            control: Control::default(),
            leases: Arc::new(Leases::none()),
            gh: PathBuf::from("gh"),
            blockers: std::sync::Arc::default(),
        }
    }

    /// The identity a request names. Every method but `hello` goes through here, so no
    /// response holds rows of another identity than the one asked for.
    pub(crate) fn identity(&self, name: &str) -> Result<&Served, ErrorObject> {
        let found = if cfg!(mutant = "mutant_api_first_identity") {
            // Mutant: the identity argument is ignored.
            self.identities.values().next()
        } else {
            self.identities.get(name)
        };
        found.ok_or_else(|| {
            ErrorObject::new(
                code::UNKNOWN_IDENTITY,
                format!("this daemon serves no identity named {name:?}"),
            )
        })
    }
}

/// Why the daemon stopped other than by a signal.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Another instance listens at the endpoint.
    Running {
        endpoint: Endpoint,
        pid: Option<u32>,
    },
    /// Anything else: the endpoint, a store, an ingest.
    Other(String),
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Runs the daemon until `stop` completes, then shuts down: stops listening (removing a Unix
/// socket), stops every ingest after its pass in progress, and closes every store, which
/// checkpoints and truncates its WAL.
pub(crate) async fn run(
    config: Config,
    config_path: PathBuf,
    endpoint: Endpoint,
    operator_file: PathBuf,
    stop: impl Future<Output = ()>,
) -> Result<(), Failure> {
    let listener = listen::claim(&endpoint).await.map_err(|e| match e {
        ClaimError::Running(pid) => Failure::Running {
            endpoint: endpoint.clone(),
            pid,
        },
        ClaimError::Io(e) => Failure::Other(format!("cannot listen: {e}")),
    })?;

    // The operator token's directory: the session shims' (E16). Every daemon of the user may
    // share it, so the lease journal is named after the token file, not put in it (E25).
    let lease_dir = operator_file
        .parent()
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_owned);
    let lease_journal = crate::leases::journal_path(&operator_file);
    // A fresh operator token at every start, outside every checkout (#67).
    let operator = match operator_token(&config, operator_file) {
        Ok(operator) => operator,
        Err(e) => {
            listener.close();
            return Err(Failure::Other(e));
        }
    };

    // A restart starts a new epoch, so a client's old sequence is never taken for a new one.
    let epoch = format!("{}-{}", now_ms(), std::process::id());
    let identities = match open(&config, &epoch, events::Options::default()).await {
        Ok(identities) => identities,
        Err((opened, e)) => {
            listener.close();
            shut_down(opened).await;
            operator.withdraw();
            return Err(Failure::Other(e));
        }
    };
    crate::log::log!(
        "bosund: listening at {endpoint}; {} identities",
        identities.len()
    );
    // The lease manager (#8, E15, E25): one for every loop and the API, journalled per daemon,
    // in a file named after its operator token (two daemons of one user share nothing).
    let leases = match Leases::new(&config, &lease_journal) {
        Ok(leases) => Arc::new(leases),
        Err(e) => {
            crate::log::log!("bosund: the resources cannot be leased: {e}");
            let mut empty = config.clone();
            empty.resources.clear();
            Arc::new(
                Leases::new(&empty, &lease_journal)
                    .expect("a table without resources is always valid"),
            )
        }
    };
    // The notification drainers hold their sends while the kill switch is thrown, and heat's
    // timer its drafts (#252).
    for served in identities.values() {
        served.notify.attach(operator.clone());
        served.heat.attach(operator.clone());
    }
    // Kept to withdraw the token at the end: the state may outlive shutdown.
    let control = operator.clone();
    let state = Arc::new(State {
        started_ms: now_ms(),
        identities,
        credentials: Credentials::default(),
        control: operator,
        leases: leases.clone(),
        gh: PathBuf::from("gh"),
        blockers: std::sync::Arc::default(),
    });

    let progress = tokio::spawn(watch_ingest(state.clone()));
    // The configuration in force, replaced by each valid edit of the file (#55, #62).
    let (config_tx, config_rx) = watch::channel(Arc::new(config.clone()));
    let watcher = config_watch::spawn(
        config_path,
        config_tx,
        Arc::new(SystemProbe::new()),
        config_watch::INTERVAL,
        config_watch::Reported::default(),
    );
    let budget = tokio::spawn(follow_budget(state.clone(), config_rx.clone()));
    let loops = start_loops(&config, &state, &config_rx, &endpoint, &leases, &lease_dir);
    drop(config_rx);
    serve(listener, &state, stop).await;
    // The watcher holds the sender: without it every loop ends, killing its child first.
    watcher.abort();
    let _ = watcher.await;
    for task in loops {
        let _ = task.await;
    }
    progress.abort();
    let _ = progress.await;
    budget.abort();
    let _ = budget.await;
    match Arc::try_unwrap(state) {
        Ok(state) => shut_down(state.identities).await,
        Err(_) => crate::log::log!("bosund: a connection outlived shutdown; stores left to the OS"),
    }
    control.withdraw();
    crate::log::log!("bosund: stopped");
    Ok(())
}

/// Writes a fresh operator token to `file` and returns the control state that admits it.
fn operator_token(config: &Config, file: PathBuf) -> Result<Control, String> {
    let checkouts: Vec<&std::path::Path> =
        config.repos.values().map(|r| r.path.as_path()).collect();
    let token = control::issue(&file, &checkouts)?;
    Ok(Control::with_token(&token, Some(file)))
}

/// Registers every configured repository of `identity` by its name, as one set (#132): a
/// repository whose configured path differs from its stored one has moved, and its row (with
/// its items and history) follows it. Returns a line for each move, to be said once the write
/// succeeded: afterwards the stored path is the configured one.
async fn register_named(
    store: &Store,
    config: &Config,
    identity: &str,
) -> Result<Vec<String>, bosun_store::Error> {
    let stored = store.reader().repos().await?;
    let mut lines = Vec::new();
    let mut batch = Vec::new();
    for (name, repo) in config.repos.iter().filter(|(_, r)| r.identity == identity) {
        let moved = stored
            .iter()
            .find(|row| row.name.as_deref() == Some(name.as_str()))
            .filter(|row| row.path != repo.key);
        if let Some(row) = moved {
            lines.push(format!(
                "bosund: repository {name}: its path moved from {} to {}; its items and \
                 history follow it",
                row.path, repo.key
            ));
        }
        batch.push(bosun_store::Configured {
            name: name.clone(),
            path: repo.key.clone(),
        });
    }
    store
        .writer()
        .write(vec![bosun_store::Write::Configured(batch)])
        .await?;
    Ok(lines)
}

/// Opens each identity's store and starts its ingest. On failure, what was opened is returned
/// with the error so it can be closed.
// Long: one step per part of an identity, each with its failure.
#[allow(clippy::too_many_lines)]
pub(crate) async fn open(
    config: &Config,
    epoch: &str,
    options: events::Options,
) -> Result<BTreeMap<String, Served>, (BTreeMap<String, Served>, String)> {
    let mut identities = BTreeMap::new();
    // Every opened identity's reader: what `mutant_notify_shared_channel` reaches across.
    let everyone = crate::notify_outbox::Everyone::default();
    for plan in bosun_ingest::plans(config) {
        let store = match Store::open(&plan.database, StoreOptions::default()).await {
            Ok(store) => store,
            Err(e) => {
                let e = format!(
                    "identity {}: {}: {e}",
                    plan.identity,
                    plan.database.display()
                );
                return Err((identities, e));
            }
        };
        let ingest = Ingest::new(
            claude::Parser,
            plan.claude_projects.clone(),
            &store,
            IngestOptions::default(),
        );
        match register_named(&store, config, &plan.identity).await {
            Ok(moves) => {
                for line in moves {
                    crate::log::log!("{line}");
                }
            }
            Err(e) => {
                let _ = store.close().await;
                return Err((identities, format!("identity {}: {e}", plan.identity)));
            }
        }
        if let Err(e) = ingest.register_repos(&plan.repo_roots).await {
            let _ = store.close().await;
            return Err((identities, format!("identity {}: {e}", plan.identity)));
        }
        // Every loop of the identity recovers under this start's number (#68).
        let boot = match executor::next_boot(store.reader(), store.writer()).await {
            Ok(boot) => boot,
            Err(e) => {
                let _ = store.close().await;
                return Err((
                    identities,
                    format!(
                        "identity {}: the start cannot be recorded: {e}",
                        plan.identity
                    ),
                ));
            }
        };
        let repos = config
            .repos
            .iter()
            .filter(|(_, repo)| repo.identity == plan.identity)
            .map(|(name, repo)| (name.clone(), repo.clone()))
            .collect::<Vec<_>>();
        let boards: BTreeMap<String, Result<executor::board::Board, String>> = repos
            .iter()
            .map(|(name, repo)| (name.clone(), executor::board::Board::of(config, repo)))
            .collect();
        let commits = Commits::new(
            store.reader().clone(),
            store.writer().clone(),
            repos.clone(),
        );
        let commit_task = commits.spawn();
        // Heat publishes a repository's proposals to that repository's board only (#252).
        let heat_boards = boards
            .iter()
            .filter_map(|(name, board)| Some((name.clone(), board.as_ref().ok()?.queue.clone())))
            .collect();
        let heat = crate::heat::Heat::of(&store, repos.clone(), heat_boards);
        let heat_task = heat.spawn(plan.identity.clone());
        // The identity's notification drainer (#9): its own store and credential store only.
        let notify = crate::notify::Handle::started(&plan.identity, &store, &everyone);
        let presets = config
            .identities
            .get(&plan.identity)
            .map_or_else(BTreeMap::new, |i| i.presets.clone());
        let author_allowlist = config
            .identities
            .get(&plan.identity)
            .map_or_else(Vec::new, |i| {
                i.author_allowlist
                    .iter()
                    .map(|a| a.to_ascii_lowercase())
                    .collect()
            });
        identities.insert(
            plan.identity.clone(),
            Served {
                heat,
                heat_task,
                name: plan.identity,
                database: plan.database,
                transcripts: plan.claude_projects,
                repos,
                boards,
                author_allowlist,
                resources: config.resources.keys().cloned().collect(),
                presets,
                store,
                ingest: bosun_ingest::spawn(ingest),
                commits,
                commit_task,
                events: Events::new(epoch, options),
                boot,
                budget: std::sync::Mutex::new(config.budget.clone()),
                notify,
            },
        );
    }
    Ok(identities)
}

pub(crate) async fn shut_down(identities: BTreeMap<String, Served>) {
    for (name, served) in identities {
        served.commit_task.abort();
        let _ = served.commit_task.await;
        served.heat_task.abort();
        let _ = served.heat_task.await;
        served.notify.stop().await;
        if let Err(e) = served.ingest.shutdown().await {
            crate::log::log!("bosund: identity {name}: ingest: {e}");
        }
        if let Err(e) = served.store.close().await {
            crate::log::log!("bosund: identity {name}: closing the store: {e}");
        }
    }
}

/// Accepts connections until `stop` completes, then ends every connection.
pub(crate) async fn serve(
    mut listener: Listener,
    state: &Arc<State>,
    stop: impl Future<Output = ()>,
) {
    let mut connections = JoinSet::new();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    connections.spawn(connection(state.clone(), stream));
                }
                Err(e) => {
                    crate::log::log!("bosund: accept: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
    listener.close();
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

/// Answers the requests of one connection, one at a time, until it closes or subscribes; a
/// subscribed connection carries its events until either side ends it.
async fn connection(state: Arc<State>, stream: Box<dyn Stream>) {
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let mut conn = api::Connection::default();
    while let Ok(Some(line)) = framing::read_line(&mut read).await {
        if line.trim().is_empty() {
            continue;
        }
        match api::handle_line(&state, &mut conn, &line).await {
            Answer::Reply(None) => {}
            Answer::Reply(Some(response)) => {
                if framing::write_message(&mut write, &response).await.is_err() {
                    return;
                }
            }
            Answer::Subscribe(response, subscriber) => {
                // The stream needs nothing else of the state; a shutdown need not wait for it.
                drop(state);
                if framing::write_message(&mut write, &response).await.is_ok() {
                    stream_events(read, write, subscriber).await;
                }
                return;
            }
        }
    }
}

/// Writes a subscriber's events until the client goes away, falls behind the ring (it is sent
/// a resync), or stalls a write beyond the stream's limit. Nothing here holds the ring while it
/// writes, so a slow client slows nobody else.
async fn stream_events(
    mut read: impl AsyncRead + Unpin,
    mut write: impl AsyncWrite + Unpin,
    mut subscriber: Subscriber,
) {
    let stall = subscriber.stall();
    // What the client sends after subscribing is read only to see the stream end.
    let mut ignored = [0u8; 512];
    loop {
        match subscriber.take(BATCH) {
            Batch::Lagged(resync) => {
                let _ = tokio::time::timeout(stall, async {
                    write.write_all(&resync).await?;
                    write.flush().await
                })
                .await;
                return;
            }
            Batch::Events(batch) if batch.is_empty() => {
                tokio::select! {
                    () = subscriber.changed() => {}
                    read = read.read(&mut ignored) => {
                        if matches!(read, Ok(0) | Err(_)) {
                            return;
                        }
                    }
                }
            }
            Batch::Events(batch) => {
                let written = tokio::time::timeout(stall, async {
                    for event in &batch {
                        write.write_all(&event.line).await?;
                    }
                    write.flush().await
                })
                .await;
                match (written, batch.last()) {
                    (Ok(Ok(())), Some(last)) => subscriber.delivered(last.seq),
                    // A broken or stalled client is dropped.
                    _ => return,
                }
            }
        }
    }
}

/// Publishes each identity's ingest progress: `ingest_progress` when it parsed more bytes,
/// `ingest_pass` or `ingest_failed` when the outcome of its last timed pass changed.
async fn watch_ingest(state: Arc<State>) {
    /// What was last published of an identity: bytes parsed, and the last pass's outcome.
    type Seen = (u64, Option<Result<Report, String>>);
    let mut seen: BTreeMap<&str, Seen> = BTreeMap::new();
    let mut tick = tokio::time::interval(PROGRESS_INTERVAL);
    loop {
        tick.tick().await;
        for (name, served) in &state.identities {
            let (parsed, last) = seen.entry(name.as_str()).or_default();
            let now = served.ingest.parsed_bytes();
            if now != *parsed {
                *parsed = now;
                served.events.publish(EventBody::IngestProgress {
                    parsed_since_start: Wide(now),
                });
            }
            let pass = served.ingest.last_pass();
            if pass != *last {
                if let Some(outcome) = &pass {
                    served.events.publish(api::pass_event(false, outcome));
                }
                *last = pass;
            }
        }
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

/// Starts the loop of every repository with a queue: a local file (#62) or a Projects v2 board
/// (#99).
fn start_loops(
    config: &Config,
    state: &State,
    config_rx: &watch::Receiver<Arc<Config>>,
    endpoint: &Endpoint,
    leases: &Arc<crate::leases::Leases>,
    daemon_dir: &std::path::Path,
) -> Vec<JoinHandle<()>> {
    let agent = bosun_config::tools::find_program("claude", std::env::var_os("PATH").as_deref());
    let mcp = executor::find_mcp();
    let shim = executor::find_shim();
    let daemon_id = daemon_id();
    // The trees of every loop, which no loop's process sweep kills (#2).
    let live = Arc::new(executor::Live::default());
    let mut loops = Vec::new();
    for (name, repo) in &config.repos {
        let Some(served) = state.identities.get(&repo.identity) else {
            continue;
        };
        // The board: a local file, or a Projects v2 board connected at the loop's first poll
        // (#99), polled at the backend's active pace rather than the local file's, backing
        // off while idle (#106). The API reads and writes the same one (#111).
        let board = match served.boards.get(name) {
            Some(Ok(board)) => board.clone(),
            Some(Err(e)) if repo.queue.is_some() => {
                crate::log::log!("bosund: repository {name}: {e}; its loop does not run");
                continue;
            }
            _ => continue,
        };
        let (idle_backoff, poll) = if board.idle_backoff {
            (true, bosun_queue::projects_v2::ACTIVE)
        } else {
            (false, LOOP_POLL)
        };
        let work_dir = served
            .database
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("bosun-work")
            .join(&served.name);
        let options = executor::Options {
            repo: name.clone(),
            daemon_id: daemon_id.clone(),
            agent: agent.clone(),
            work_dir,
            poll,
            idle_backoff,
            recheck: Duration::from_mins(1),
            question_grace: executor::QUESTION_GRACE,
            pr_poll: executor::PR_POLL,
            mcp: mcp.clone(),
            shim: shim.clone(),
            daemon_dir: daemon_dir.to_owned(),
            endpoint: endpoint.clone(),
            handshake: executor::HANDSHAKE,
            boot: Some(served.boot),
            watch_every: executor::WATCH_EVERY,
            #[cfg(test)]
            failpoint: None,
        };
        let deps = executor::Deps {
            reader: served.store.reader().clone(),
            writer: served.store.writer().clone(),
            events: served.events.clone(),
            queue: board.queue,
            visibility: board.visibility,
            spawner: Arc::new(NativeSpawner),
            sessions: Arc::new(executor::ThroughShim),
            power: Arc::new(SystemPower),
            logins: Arc::new(executor::GhLogins),
            credentials: state.credentials.clone(),
            clock: Arc::new(executor::SystemClock::new()),
            alive: Arc::new(bosun_proc::is_running),
            control: state.control.clone(),
            leases: leases.clone(),
            blockers: state.blockers.clone(),
            live: live.clone(),
            free_space: Arc::new(executor::Disk),
            forge: Arc::new(executor::GhForge),
            timings: Arc::default(),
        };
        crate::log::log!("bosund: repository {name}: the loop runs");
        loops.push(tokio::spawn(
            executor::Loop::new(options, deps, config_rx.clone()).run(),
        ));
    }
    loops
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration of identity `test` whose repositories are `repos` (name, directory
    /// under `dir`).
    fn config(dir: &std::path::Path, repos: &[(&str, &str)]) -> Config {
        use std::fmt::Write as _;
        for sub in ["claude", "db"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let mut text = format!(
            "[identity.test]\n\
             claude_config_dir = '{claude}'\n\
             database = '{db}'\n\
             github_login = 'synthetic-login'\n\n",
            claude = dir.join("claude").display(),
            db = dir.join("db").join("bosun.db").display(),
        );
        for (name, sub) in repos {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            writeln!(
                text,
                "[repo.{name}]\npath = '{}'\nidentity = 'test'\n",
                dir.join(sub).display()
            )
            .unwrap();
        }
        bosun_config::parse(&text, &SystemProbe::new()).unwrap()
    }

    /// #132: registering the configured repositories says a move once, in the line it returns
    /// for the caller to log after the write; registering again says nothing, and a rename at
    /// the same path or a swap of two paths opens the store as well.
    #[tokio::test]
    async fn registering_the_configured_repositories_says_a_move_once() {
        let dir = tempfile::tempdir().unwrap();
        let first = config(dir.path(), &[("demo", "repo"), ("beta", "beta")]);
        let store = Store::open(
            dir.path().join("db").join("bosun.db"),
            StoreOptions::default(),
        )
        .await
        .unwrap();
        let none: [String; 0] = [];
        assert_eq!(register_named(&store, &first, "test").await.unwrap(), none);

        let moved = config(dir.path(), &[("demo", "moved"), ("beta", "beta")]);
        let lines = register_named(&store, &moved, "test").await.unwrap();
        let (from, to) = (&first.repos["demo"].key, &moved.repos["demo"].key);
        assert_eq!(
            lines,
            [format!(
                "bosund: repository demo: its path moved from {from} to {to}; its items and \
                 history follow it"
            )]
        );
        let none: [String; 0] = [];
        assert_eq!(register_named(&store, &moved, "test").await.unwrap(), none);
        assert_eq!(store.reader().repos().await.unwrap().len(), 2);

        let renamed = config(dir.path(), &[("demo2", "moved"), ("beta", "beta")]);
        let none: [String; 0] = [];
        assert_eq!(
            register_named(&store, &renamed, "test").await.unwrap(),
            none
        );
        let swapped = config(dir.path(), &[("demo2", "beta"), ("beta", "moved")]);
        assert_eq!(
            register_named(&store, &swapped, "test")
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(store.reader().repos().await.unwrap().len(), 2);
        store.close().await.unwrap();
    }
}
