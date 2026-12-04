//! What the daemon serves: one store, one ingest and one event stream per identity (#2, rule
//! 4), and the start-up and shutdown around them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{EventBody, Wide};
use bosun_client::framing;
use bosun_client::{Endpoint, Stream};
use bosun_config::{Budget, Config, Identity, Repo, SystemProbe};
use bosun_ingest::{Handle, Ingest, Options as IngestOptions, claude, codex};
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
use crate::repo_set::RepoSet;

/// How often the ingest's counters are compared for `ingest_progress` and `ingest_pass`.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// The most events written to a subscriber in one batch.
const BATCH: usize = 256;

/// One identity: its own store, transcript ingests and event stream.
#[derive(Debug)]
pub(crate) struct Served {
    pub(crate) name: String,
    pub(crate) database: PathBuf,
    pub(crate) transcripts: PathBuf,
    /// The repositories bound to this identity now, by name, and the board of each, built once
    /// and shared by its loop and the API (#111). The commit reader and heat share the set: a
    /// reader takes a snapshot at each use (#10).
    pub(crate) repos: RepoSet,
    worktrees: Mutex<BTreeMap<String, Arc<executor::workspace::Registry>>>,
    /// The logins whose card text the snapshot inlines (`author_allowlist`), lowercased: what
    /// `queue.get` needs to tell an edit waiting for the next claim (#70).
    pub(crate) author_allowlist: Vec<String>,
    /// Serializes issue reads followed by writes to the shared cache of this identity.
    pub(crate) issue_writes: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pub(crate) issue_github: Option<Arc<bosun_queue::projects_v2::fake::FakeGitHub>>,
    /// The names of `[resource.<name>]` as read at start (#8): what the lint of a repository
    /// in worktree mode admits in `needs`.
    pub(crate) resources: std::collections::BTreeSet<String>,
    /// The configuration in force for card lint and budget reads.
    config: LiveConfig,
    /// Keeps a confirmed Ready placement and a live settings publication ordered.
    pub(crate) settings_revision: tokio::sync::RwLock<u64>,
    pub(crate) store: Store,
    pub(crate) ingest: Handle,
    pub(crate) codex_ingest: Option<Handle>,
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
    /// The identity's notification channels' credential store (#9): the OS's, one in memory
    /// in tests; and the drainer of its notification outbox.
    pub(crate) notify: crate::notify::Handle,
    pub(crate) telegram_health: crate::telegram_bot::Health,
}

#[derive(Debug)]
struct ServedConfig {
    current: Arc<Config>,
    /// Kept at its last value if the identity is removed.
    identity: Identity,
}

/// A shared read handle to the configuration in force.
#[derive(Debug, Clone)]
pub(crate) struct LiveConfig {
    settings: Arc<Mutex<ServedConfig>>,
}

impl LiveConfig {
    pub(crate) fn snapshot(&self) -> Arc<Config> {
        self.settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .clone()
    }
}

impl Served {
    /// The configuration in force, including paths reserved by other identities.
    pub(crate) fn config_snapshot(&self) -> Arc<Config> {
        self.config.snapshot()
    }

    pub(crate) fn live_config(&self) -> LiveConfig {
        self.config.clone()
    }

    pub(crate) fn worktrees(&self, repo: &str) -> Arc<executor::workspace::Registry> {
        self.worktrees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(repo.to_owned())
            .or_default()
            .clone()
    }

    /// Prevent a config reload or a new loop registry from crossing the cleanup removal.
    #[cfg(windows)]
    pub(crate) fn with_cleanup_registry<T>(
        &self,
        expected_config: &Arc<Config>,
        repo: &str,
        expected_registry: &Arc<executor::workspace::Registry>,
        remove: impl FnOnce() -> T,
    ) -> Option<T> {
        let config = self.config.settings.lock().ok()?;
        let registries = self.worktrees.lock().ok()?;
        (Arc::ptr_eq(&config.current, expected_config)
            && registries
                .get(repo)
                .is_some_and(|registry| Arc::ptr_eq(registry, expected_registry)))
        .then(remove)
    }

    /// Each loop starts with its own registry, which the inventory can also read.
    pub(crate) fn start_worktrees(&self, repo: &str) -> Arc<executor::workspace::Registry> {
        let registry = Arc::new(executor::workspace::Registry::default());
        self.worktrees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(repo.to_owned(), registry.clone());
        registry
    }

    pub(crate) fn ingests(&self) -> impl Iterator<Item = (&'static str, &Handle)> {
        std::iter::once((claude::PROVIDER, &self.ingest)).chain(
            self.codex_ingest
                .as_ref()
                .map(|handle| (codex::PROVIDER, handle)),
        )
    }

    pub(crate) fn parsed_bytes(&self) -> u64 {
        self.ingests()
            .map(|(_, handle)| handle.parsed_bytes())
            .sum()
    }

    /// The names of the repositories the identity serves now, in name order.
    pub(crate) fn repo_names(&self) -> Vec<String> {
        self.repos
            .snapshot()
            .list
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// `[budget]` as in force now.
    pub(crate) fn budget(&self) -> Budget {
        self.config
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .budget
            .clone()
    }

    pub(crate) fn identity_config(&self) -> Identity {
        self.config
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .identity
            .clone()
    }

    /// The live settings of a served repository and identity, read from one configuration.
    /// A repository still served during removal or reassignment uses its admitted settings.
    pub(crate) fn lint_config(&self, name: &str, admitted: &Repo) -> (Repo, Identity, Budget) {
        let config = self
            .config
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let repo = config
            .current
            .repos
            .get(name)
            .filter(|repo| repo.identity == self.name)
            .unwrap_or(admitted);
        (
            repo.clone(),
            config.identity.clone(),
            config.current.budget.clone(),
        )
    }
}

fn spawn_config_follower(
    state: Arc<State>,
    config: watch::Receiver<Arc<Config>>,
) -> JoinHandle<()> {
    tokio::spawn(async move { follow_config(&state, config).await })
}

/// Keeps the served card settings and budgets on the configuration in force.
pub(super) async fn follow_config(state: &State, mut config: watch::Receiver<Arc<Config>>) {
    while config.changed().await.is_ok() {
        let current = config.borrow_and_update().clone();
        for served in state.identities.values() {
            let mut revision = served.settings_revision.write().await;
            let mut config = served
                .config
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            config.current = current.clone();
            if let Some(identity) = current.identities.get(&served.name) {
                let mut identity = identity.clone();
                // Mutant (`mutant_api_presets_at_start`): the API keeps the presets read at start.
                if bosun_mutant::mutant!("mutant_api_presets_at_start") {
                    identity.presets.clone_from(&config.identity.presets);
                }
                config.identity = identity;
            }
            *revision += 1;
        }
    }
}

/// Everything a request can reach.
#[derive(Debug)]
pub(crate) struct State {
    pub(crate) started_ms: i64,
    /// The runners available to the API and the loops.
    pub(crate) runners: executor::provider::Runners,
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
            runners: executor::provider::Runners::default(),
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
        let found = if bosun_mutant::mutant!("mutant_api_first_identity") {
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
    /// The configured HTTP listener could not start.
    Config(String),
    /// Anything else: the endpoint, a store, an ingest.
    Other(String),
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

struct Listeners {
    local: Listener,
    #[cfg(feature = "web")]
    web: Option<crate::web::Server>,
}

impl Listeners {
    async fn claim(
        config: &Config,
        endpoint: &Endpoint,
        operator_file: &Path,
    ) -> Result<Self, Failure> {
        #[cfg(not(feature = "web"))]
        {
            let _ = operator_file;
            if config.daemon.web_port.is_some() {
                return Err(Failure::Config(
                    "daemon.web_port requires bosund built with the `web` feature".to_owned(),
                ));
            }
        }
        let local = listen::claim(endpoint).await.map_err(|e| match e {
            ClaimError::Running(pid) => Failure::Running {
                endpoint: endpoint.clone(),
                pid,
            },
            ClaimError::Io(e) => Failure::Other(format!("cannot listen: {e}")),
        })?;
        #[cfg(feature = "web")]
        let web = match crate::web::Server::configured(config, operator_file).await {
            Ok(web) => web,
            Err(e) => {
                local.close();
                return Err(Failure::Config(e));
            }
        };
        Ok(Self {
            local,
            #[cfg(feature = "web")]
            web,
        })
    }

    fn close(self) {
        #[cfg(feature = "web")]
        drop(self.web);
        self.local.close();
    }

    async fn serve(
        self,
        state: &Arc<State>,
        operator_token: String,
        stop: impl Future<Output = ()>,
    ) {
        #[cfg(feature = "web")]
        let stop = async {
            if let Some(web) = self.web {
                web.serve(state, operator_token, stop).await;
            } else {
                drop(operator_token);
                stop.await;
            }
        };
        #[cfg(not(feature = "web"))]
        drop(operator_token);
        serve(self.local, state, stop).await;
    }
}

/// Start the shared config watcher and give the dashboard its read and save interface.
fn watch_config(
    path: PathBuf,
    config: &Config,
    #[cfg(feature = "web")] web: Option<&mut crate::web::Server>,
    #[cfg(feature = "web")] operator_token: &str,
) -> (
    watch::Receiver<Arc<Config>>,
    config_watch::Baseline,
    JoinHandle<()>,
) {
    let (tx, rx) = watch::channel(Arc::new(config.clone()));
    // The registry adds each repository it serves to this restart baseline (#10).
    let baseline = config_watch::Baseline::new(config.clone());
    let probe = Arc::new(SystemProbe::new());
    let reported = config_watch::Reported::default();
    #[cfg(feature = "web")]
    if let Some(web) = web {
        web.attach_repo_settings(crate::web::SettingsFile::new(
            path.clone(),
            rx.clone(),
            reported.clone(),
            baseline.clone(),
            probe.clone(),
            operator_token,
        ));
    }
    let task = config_watch::spawn(
        path,
        tx,
        probe,
        config_watch::INTERVAL,
        reported,
        baseline.clone(),
    );
    (rx, baseline, task)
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
    let listeners = Listeners::claim(&config, &endpoint, &operator_file).await?;
    #[cfg(feature = "web")]
    let mut listeners = listeners;

    // The operator token's directory: the session shims' (E16). Every daemon of the user may
    // share it, so the lease journal is named after the token file, not put in it (E25).
    let lease_dir = operator_file
        .parent()
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_owned);
    let lease_journal = crate::leases::journal_path(&operator_file);
    // What a repository added on reload is admitted against (#10).
    let token_file = operator_file.clone();
    // A fresh operator token at every start, outside every checkout (#67).
    let (operator, token) = match operator_token(&config, operator_file) {
        Ok(operator) => operator,
        Err(e) => {
            listeners.close();
            return Err(Failure::Other(e));
        }
    };

    // A restart starts a new epoch, so a client's old sequence is never taken for a new one.
    let epoch = format!("{}-{}", now_ms(), std::process::id());
    let identities = match open_with_pauses(&config, &epoch, &operator).await {
        Ok(identities) => identities,
        Err((opened, e)) => {
            listeners.close();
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
        runners: crate::loops::find_runners(),
        identities,
        credentials: Credentials::default(),
        control: operator,
        leases: leases.clone(),
        gh: PathBuf::from("gh"),
        blockers: std::sync::Arc::default(),
    });

    let progress = tokio::spawn(watch_ingest(state.clone()));
    let (config_rx, baseline, watcher) = watch_config(
        config_path,
        &config,
        #[cfg(feature = "web")]
        listeners.web.as_mut(),
        #[cfg(feature = "web")]
        &token,
    );
    let config_follower = spawn_config_follower(state.clone(), config_rx.clone());
    // The sampled devices (#11 B): each sampled while an item holds it.
    let adb: Arc<dyn crate::adb::Adb> = Arc::new(crate::adb::SystemAdb);
    let devices = crate::devices::spawn(&state, &config_rx, &adb);
    let kit = crate::loops::Kit::new(&state, &endpoint, &lease_dir);
    let mut loops = crate::loops::Loops::new(Arc::new(kit), config_rx.clone());
    loops.start_all(&config, &state);
    let registry = tokio::spawn(loops.run(state.clone(), config_rx, baseline, token_file));
    let telegram = crate::telegram_bot::start(&state, config.daemon.telegram_bot.as_ref()).await;
    listeners.serve(&state, token, stop).await;
    if let Some(telegram) = telegram {
        telegram.stop().await;
    }
    // The watcher holds the sender: without it the registry and every loop end, killing each
    // loop's child first.
    watcher.abort();
    let _ = watcher.await;
    let _ = registry.await;
    progress.abort();
    let _ = progress.await;
    config_follower.abort();
    let _ = config_follower.await;
    for device in devices {
        device.abort();
        let _ = device.await;
    }
    match Arc::try_unwrap(state) {
        Ok(state) => shut_down(state.identities).await,
        Err(_) => crate::log::log!("bosund: a connection outlived shutdown; stores left to the OS"),
    }
    control.withdraw();
    crate::log::log!("bosund: stopped");
    Ok(())
}

/// Writes a fresh operator token to `file` and prepares its control state.
fn operator_token(config: &Config, file: PathBuf) -> Result<(Control, String), String> {
    let checkouts: Vec<&std::path::Path> =
        config.repos.values().map(|r| r.path.as_path()).collect();
    let token = control::issue(&file, &checkouts)?;
    Ok((Control::with_token(&token, Some(file)), token))
}

/// Opens the identities and restores admission before the daemon can start any loop.
pub(crate) async fn open_with_pauses(
    config: &Config,
    epoch: &str,
    control: &Control,
) -> Result<BTreeMap<String, Served>, (BTreeMap<String, Served>, String)> {
    let identities = open(config, epoch, events::Options::default()).await?;
    for served in identities.values() {
        if let Err(e) = control.restore_pauses(served).await {
            let error = format!(
                "identity {}: cannot restore operator pauses: {e}",
                served.name
            );
            return Err((identities, error));
        }
    }
    Ok(identities)
}

/// Registers every configured repository of `identity` by its name, as one set (#132): a
/// repository whose configured path differs from its stored one has moved, and its row (with
/// its items and history) follows it. Returns a line for each move, to be said once the write
/// succeeded: afterwards the stored path is the configured one.
pub(crate) async fn register_named(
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

/// Opens each identity's store and starts its ingests. On failure, what was opened is returned
/// with the error so it can be closed.
// Long: one step per part of an identity, each with its failure.
#[allow(clippy::too_many_lines)]
pub(crate) async fn open(
    config: &Config,
    epoch: &str,
    options: events::Options,
) -> Result<BTreeMap<String, Served>, (BTreeMap<String, Served>, String)> {
    let mut identities = BTreeMap::new();
    let current = Arc::new(config.clone());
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
        if let Err(e) = store
            .writer()
            .write(vec![bosun_store::Write::RecoverBatchChecks {
                at_ms: crate::overview::now_ms(),
            }])
            .await
        {
            let _ = store.close().await;
            return Err((
                identities,
                format!(
                    "identity {}: cannot recover full checks: {e}",
                    plan.identity
                ),
            ));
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
            .map(|(name, repo)| {
                let board = executor::board::Board::of(
                    config,
                    name,
                    repo,
                    Some((store.reader(), store.writer())),
                );
                (name.clone(), board)
            })
            .collect();
        // One set of the identity's repositories, which the API, the commit reader and heat
        // read at each use (#10).
        let repos = RepoSet::new(repos, boards);
        let identity = config.identities[&plan.identity].clone();
        let author_allowlist = identity
            .author_allowlist
            .iter()
            .map(|a| a.to_ascii_lowercase())
            .collect();
        let settings = LiveConfig {
            settings: Arc::new(Mutex::new(ServedConfig {
                current: current.clone(),
                identity,
            })),
        };
        let commits = Commits::new(
            store.reader().clone(),
            store.writer().clone(),
            repos.clone(),
            #[cfg(feature = "web")]
            settings.clone(),
        );
        let commit_task = commits.spawn();
        // Heat publishes a repository's proposals to that repository's board only (#252).
        let heat = crate::heat::Heat::of(&store, repos.clone());
        let heat_task = heat.spawn(plan.identity.clone());
        // The identity's notification drainer (#9): its own store and credential store only.
        let notify = crate::notify::Handle::started(&plan.identity, &store, &everyone);
        // Mutant (`mutant_state_codex_ingest_not_started`): skip the configured Codex ingest.
        let codex_ingest = if bosun_mutant::mutant!("mutant_state_codex_ingest_not_started") {
            None
        } else {
            plan.codex_sessions.map(|root| {
                bosun_ingest::spawn(Ingest::new(
                    codex::Parser,
                    root,
                    &store,
                    IngestOptions::default(),
                ))
            })
        };
        identities.insert(
            plan.identity.clone(),
            Served {
                heat,
                heat_task,
                name: plan.identity,
                database: plan.database,
                transcripts: plan.claude_projects,
                repos,
                worktrees: Mutex::default(),
                author_allowlist,
                issue_writes: tokio::sync::Mutex::new(()),
                #[cfg(test)]
                issue_github: None,
                resources: config.resources.keys().cloned().collect(),
                config: settings,
                settings_revision: tokio::sync::RwLock::new(0),
                store,
                ingest: bosun_ingest::spawn(ingest),
                codex_ingest,
                commits,
                commit_task,
                events: Events::new(epoch, options),
                boot,
                notify,
                telegram_health: crate::telegram_bot::Health::default(),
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
        for (provider, handle) in std::iter::once((claude::PROVIDER, served.ingest))
            .chain(served.codex_ingest.map(|handle| (codex::PROVIDER, handle)))
        {
            if let Err(e) = handle.shutdown().await {
                crate::log::log!("bosund: identity {name}: {provider} ingest: {e}");
            }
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
/// `ingest_pass` or `ingest_failed` for each provider's timed pass.
async fn watch_ingest(state: Arc<State>) {
    let mut parsed = BTreeMap::<&str, u64>::new();
    let mut passes = BTreeMap::<(&str, &str), u64>::new();
    let mut tick = tokio::time::interval(PROGRESS_INTERVAL);
    loop {
        tick.tick().await;
        for (name, served) in &state.identities {
            let seen = parsed.entry(name).or_default();
            let now = served.parsed_bytes();
            if now != *seen {
                *seen = now;
                served.events.publish(EventBody::IngestProgress {
                    parsed_since_start: Wide(now),
                });
            }
            for (provider, handle) in served.ingests() {
                let seen = passes.entry((name, provider)).or_default();
                if let Some((number, outcome)) = handle.last_timed_pass()
                    && number != *seen
                {
                    *seen = number;
                    served.events.publish(api::pass_event(false, &outcome));
                }
            }
        }
    }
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

    #[tokio::test]
    async fn an_identity_with_a_codex_home_ingests_its_rollouts() {
        const THREAD: &str = "00000000-0000-4000-8000-014100000000";
        const CLAUDE_FILE: &str =
            "projects/-fixture-repo-a/00000000-0000-4000-8000-001100000000.jsonl";
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path(), &[]);
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let home = dir.path().join("codex");
        let relative = format!("sessions/2000/01/14/rollout-2000-01-14T00-00-00-{THREAD}.jsonl");
        let rollout = home.join(&relative);
        std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
        let codex_size =
            std::fs::copy(fixtures.join("codex/two-turns").join(relative), &rollout).unwrap();
        let claude_file = config.identities["test"]
            .claude_config_dir
            .join(CLAUDE_FILE);
        std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
        let claude_size = std::fs::copy(
            fixtures.join("claude/split-message").join(CLAUDE_FILE),
            claude_file,
        )
        .unwrap();
        let other = dir.path().join("other-claude");
        std::fs::create_dir(&other).unwrap();
        let mut without_codex = config.identities["test"].clone();
        without_codex.database = dir.path().join("other.db");
        without_codex.claude_config_dir = other;
        config.identities.insert("other".to_owned(), without_codex);
        config.identities.get_mut("test").unwrap().codex_home = Some(home);

        let identities = open(&config, "test-epoch", events::Options::default())
            .await
            .unwrap();
        let own = &identities["test"];
        let pass = own.codex_ingest.as_ref().unwrap().rescan().await.unwrap();
        assert_eq!(pass.files, 1);
        assert!(pass.failed.is_empty(), "{pass:?}");
        let keys = [(codex::PROVIDER.to_owned(), THREAD.to_owned())];
        let (_, rows) = own.store.reader().session_usage(&keys).await.unwrap();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows.iter().all(|row| row.kind == "interactive"));
        assert_eq!(rows.iter().map(|row| row.tokens.input).sum::<u64>(), 58);

        let other = &identities["other"];
        assert!(other.codex_ingest.is_none());
        let (_, rows) = other.store.reader().session_usage(&keys).await.unwrap();
        assert!(rows.is_empty(), "{rows:?}");

        let state = State {
            identities,
            ..State::empty()
        };
        let request = async |method: &str| {
            let line = serde_json::json!({
                "jsonrpc": "2.0", "method": method, "params": {"identity": "test"}, "id": 1,
            });
            let Answer::Reply(Some(response)) =
                api::handle_line(&state, &mut api::Connection::default(), &line.to_string()).await
            else {
                panic!("expected an RPC reply");
            };
            response
                .result
                .unwrap_or_else(|| panic!("{:?}", response.error))
        };
        let reingest: bosun_api::ReingestResult =
            serde_json::from_value(request("ingest.reingest").await).unwrap();
        assert_eq!(reingest.pass.files, 2);
        assert_eq!(reingest.pass.restarted, 2);
        assert_eq!(reingest.pass.failed, []);
        let status: bosun_api::IngestStatus =
            serde_json::from_value(request("ingest.status").await).unwrap();
        assert_eq!(status.files, 2);
        assert_eq!(status.size, Wide(claude_size + codex_size));
        let own = &state.identities["test"];
        assert_eq!(status.transcripts, own.transcripts.display().to_string());
        assert_eq!(
            status.parsed_since_start.0,
            own.ingest.parsed_bytes() + own.codex_ingest.as_ref().unwrap().parsed_bytes()
        );
        shut_down(state.identities).await;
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
