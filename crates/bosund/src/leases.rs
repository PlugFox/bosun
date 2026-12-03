//! The daemon's lease manager (#8, "Leases"; E1, E15, E16): one per daemon, shared by every
//! repository's loop, over the pure model of [`bosun_core::Leases`].
//!
//! - The resources are `config.resources`, read when the manager is built. A resource is
//!   instantiated by its scope: a `machine` resource is one instance named `<name>`; an
//!   `identity` resource one per identity, `<name>/<identity>`; a `repository` resource one per
//!   repository, `<name>/<repo>`. A request names the plain names and gets the instances of its
//!   own identity and repository.
//! - A holder is an item, a `bosun with` command or a post-batch check ([`Holder`]).
//!   A post-batch lease lives in memory for the lifetime of its contained check.
//! - [`Leases::acquire`] files a request and resolves when the model grants it: all or nothing,
//!   in one global order, first come first served. Dropping its future withdraws the request.
//!   A holder that already holds exactly that set is granted at once (a later session of the
//!   same item, a recovered item asking again).
//! - An item lets go of its leases while it waits (E24): Parked on a rate limit, or with its
//!   landing's fast-forward deferred. It takes them again, all or nothing, before its next
//!   session, verdict or landing re-verdict; each grant is a new `lease_wait` row per resource,
//!   and each release closes the holder's open rows.
//! - The live leases are journalled after every change, by writing a temporary file, syncing
//!   it and renaming it over the journal (E15). The journal is per daemon (E25), named after
//!   its operator token ([`journal_path`]): two daemons of one user share nothing, and the
//!   `machine` scope means one daemon's every identity and repository. Each entry names the
//!   daemon that recorded it (pid and start time) and, while one of the item's sessions runs
//!   under the session shim, that shim ([`Leases::set_shim`]).
//! - When the manager is built, an entry is kept only if its shim or its command's process
//!   still runs (E25): the entries of another daemon that still runs are never adopted. A
//!   journal that does not parse is moved to `<journal>.corrupt`, never overwritten.
//! - At run time a lease whose holder is gone is released on every tick of a loop
//!   ([`Leases::release_stale`]): an item's lease is stale only when neither this daemon
//!   recorded it nor its shim still runs (E16); a command's when its process is gone. A holder
//!   that asks again for the set it holds (an item re-attached after a restart) is re-stamped
//!   with this daemon and its store, so its lease outlives its session's shim.
//! - The wait of a granted request is written to the requesting repository's store, one
//!   `lease_wait` row per resource: filed, granted, and released with the holder (E15: the
//!   per-identity databases keep only the wait history).
//! - A `bosun with` command leases through the API ([`dispatch`], `lease.acquire` and
//!   `lease.release` under the operator token; `lease.clear` too): it polls its request
//!   ([`Leases::acquire_command`]) instead of awaiting it, its wait goes to the store of the
//!   identity it names with no item, and its lease and request end with its process.
//! - A resource with a `probe` is probed before each claim of a card that needs it (#8): the
//!   manager keeps the health of each instance as each identity probed it
//!   ([`crate::health`]), in memory, under its lock. It is not journalled: a restarted daemon
//!   probes again before its first claim.
//! - After an item's lease on a probed instance ends, the instance is watched until its probe
//!   passes again, and quarantined when it does not within the resource's `quarantine_grace`
//!   (#206, [`crate::quarantine`]): a watched or quarantined instance is blocked in the model,
//!   so no waiting item or command is granted it. A quarantine ends only by `lease.clear`
//!   (`bosun lease clear <instance>`, under the operator token, for an instance the identity
//!   can lease; [`Leases::clear_quarantine`]); a watch is never cleared, it ends by itself.
//!   `lease.acquire` refuses a quarantined instance with its word class (the probe's detail to
//!   the identity that set it) and files nothing; a command already waiting for it is withdrawn
//!   and refused at its next poll. A watched instance is not refused: the request waits.
//!   `lease.list` shows each watch and quarantine, and `status.overview` and `item.get` count a
//!   watched or quarantined instance as full ([`Leases::seen_by`]). The quarantines are
//!   journalled, with the same atomic replace, to a file of their own beside the journal ([`crate::quarantine::quarantine_path`]),
//!   never into the journal: an older daemon reads only the journal's leases and rewrites it
//!   without the keys it does not know, so a quarantine kept there would be dropped silently by
//!   a downgrade and an upgrade. The file is loaded after the journal's leases are held again
//!   (blocking first would drop a live shim's lease); one that does not parse is moved to
//!   `<file>.corrupt` and fails closed: every probed instance is quarantined. Watches are not
//!   journalled.
//! - An instance with `[resource.<name>.adb]` is a sampled device (#11 B): the sampler
//!   ([`crate::devices`]) asks for its item holders ([`Leases::item_holders`]) each period and
//!   keeps its last reading here ([`Leases::set_reading`]), in memory; `lease.list` shows it
//!   to every identity that sees the instance, since it names no holder.
//! - A sampled device whose reading is at or above a `[resource.<name>.adb.limit.<metric>]`
//!   hold is hot ([`crate::thermal`], [`Leases::set_hot`]), in memory only: it is blocked in
//!   the model as a watched instance is (its holder keeps it, its queue waits), its gate keeps
//!   a card that needs it in Ready, untold, and `lease.list` shows it. The model's block is the
//!   OR of the gates: a watch, a quarantine or the heat.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{AcquireResult, ClearResult, Method, ReleaseResult, WaitingFor, method};
use bosun_config::Config;
use bosun_core::{ItemId, Scope};
use bosun_proc::{ProcessKey, StartTime};
use bosun_store::{Write, Writer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::api::{call, failed};
use crate::executor::now_ms;
use crate::health::{Check, Health, Key, Recorded, Streak};
pub(crate) use crate::quarantine::Watch;
use crate::quarantine::{self, Gate, Loaded, Quarantines, Record};
use crate::state::{Served, State};

/// The lease journal of the daemon whose operator token is `operator_file` (E25): the token's
/// name with its extension replaced by `leases.json`, in the token's directory. The token is
/// per endpoint, its directory is not (every daemon of a user may share it), so two daemons
/// never share a journal: `bosun.token` -> `bosun.leases.json`, `bosun.sock.operator` ->
/// `bosun.sock.leases.json`.
pub(crate) fn journal_path(operator_file: &Path) -> PathBuf {
    if bosun_mutant::mutant!("mutant_leases_one_journal_per_directory") {
        // Mutant (`mutant_leases_one_journal_per_directory`): one journal per directory.
        return operator_file.with_file_name("leases.json");
    }
    operator_file.with_extension("leases.json")
}

/// An item, a `bosun with` command (E16) or a post-batch check holding a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Holder {
    /// An item, from its claim through its teardown, except while it is Parked or its
    /// landing's fast-forward is deferred (E24).
    Item(ItemId),
    /// A `bosun with` process.
    Command(ProcessKey),
    /// A contained post-batch check, which ends with this daemon.
    BatchCheck(String),
}

impl Holder {
    /// The holder as the store and the log name it: `item demo#1`, `command 1234`.
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Item(item) => format!("item {item}"),
            Self::Command(key) => format!("command {}", key.pid),
            Self::BatchCheck(repo) => format!("post-batch check of {repo}"),
        }
    }

    fn item(&self) -> Option<ItemId> {
        self.item_ref().cloned()
    }

    fn item_ref(&self) -> Option<&ItemId> {
        match self {
            Self::Item(item) => Some(item),
            Self::Command(_) | Self::BatchCheck(_) => None,
        }
    }
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// What a request is for, and where its wait is written.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) holder: Holder,
    /// The resources by their plain names, as a card's `needs` lists them.
    pub(crate) names: Vec<String>,
    /// The requesting repository: its instances of `repository` resources.
    pub(crate) repo: String,
    /// The repository's identity: its instances of `identity` resources.
    pub(crate) identity: String,
    /// The requesting repository's store; `None`: the wait is not recorded.
    pub(crate) writer: Option<Writer>,
}

/// A live lease: what the journal keeps of it.
#[derive(Debug, Clone)]
struct Entry {
    holder: Holder,
    /// The resource instances, in the global order.
    resources: Vec<String>,
    /// The daemon that recorded it.
    daemon: ProcessKey,
    /// The shim of the item's running session, in worktree mode ([`Leases::set_shim`]).
    shim: Option<ProcessKey>,
    granted_ms: i64,
    /// Where its release is written; `None` for an entry loaded from the journal.
    writer: Option<Writer>,
    /// The identity that asked for it: the only one shown who holds it ([`Leases::seen_by`]).
    /// `None` for an entry of a journal written before it was recorded: `busy` to everyone.
    identity: Option<String>,
}

/// A request the model has not granted yet.
#[derive(Debug)]
struct Waiter {
    holder: Holder,
    resources: Vec<String>,
    writer: Option<Writer>,
    /// The identity that asked.
    identity: String,
    grant: oneshot::Sender<i64>,
}

#[derive(Debug)]
struct Inner {
    model: bosun_core::Leases<Holder>,
    granted: Vec<Entry>,
    waiting: Vec<Waiter>,
    /// The probed instances' health, by instance and identity (#2: each identity its own).
    health: Health,
    /// The watched and quarantined instances (#206), each blocked in `model`.
    quarantines: Quarantines,
    /// The quarantine file could not be read and its bytes are nowhere else (#206): nothing is
    /// written to it until it is moved aside ([`Leases::save_quarantines`]).
    quarantine_held: Hold,
    /// Each sampled device's last reading (#11 B, [`Leases::set_reading`]), by instance; in
    /// memory only.
    readings: std::collections::BTreeMap<String, bosun_api::DeviceReadingView>,
    /// The sampled devices held for their heat (#11 B, [`Leases::set_hot`]), each blocked in
    /// `model`; in memory only: a restarted daemon samples again.
    hot: std::collections::BTreeMap<String, Hot>,
}

/// A sampled device held for its heat (#11 B, [`crate::thermal`]): no new lease is granted on
/// it until it cools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hot {
    /// `hot: battery 42.1 C at or above 42.0 C` ([`crate::thermal::detail`]).
    pub(crate) detail: String,
    /// When it became hot.
    pub(crate) since_ms: i64,
}

/// Whether the quarantine file is held, and whether that was logged.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// The file is written at each change.
    #[default]
    Free,
    /// Held; `told`: its hold was logged.
    Held { told: bool },
}

/// The lease manager of one daemon.
#[derive(Debug)]
pub(crate) struct Leases {
    inner: Mutex<Inner>,
    /// `[resource.<name>]`: each resource's scope, by name.
    scopes: std::collections::BTreeMap<String, Scope>,
    /// Every resource instance, in the global order.
    instances: Vec<Instance>,
    /// The journal file.
    journal: PathBuf,
    /// The quarantine file beside it ([`quarantine::quarantine_path`]).
    quarantine_file: PathBuf,
    /// This daemon's process.
    daemon: ProcessKey,
}

/// One resource instance of the table.
#[derive(Debug, Clone)]
struct Instance {
    /// `<name>`, `<name>/<identity>` or `<name>/<repo>`.
    name: String,
    scope: Scope,
    /// `[resource.<name>] kind`.
    kind: String,
    capacity: usize,
    /// The identity or repository it is of; `None` for the machine scope.
    of: Option<String>,
    /// `[resource.<name>] probe` and `probe_timeout`.
    probe: Option<(String, Duration)>,
    /// `[resource.<name>] quarantine_grace` (#206); zero: no watch.
    quarantine_grace: Duration,
    /// `[resource.<name>.adb]` (#11 B): the device is sampled while an item holds it.
    adb: Option<bosun_config::AdbDevice>,
}

/// A probed resource instance a card would lease ([`Leases::probed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Probed {
    /// The instance: `<name>`, `<name>/<identity>` or `<name>/<repo>`.
    pub(crate) instance: String,
    /// Its probe command.
    pub(crate) command: String,
    /// How long the probe may run.
    pub(crate) timeout: Duration,
}

/// The resource instances one identity can lease and who holds them, as it may see them
/// ([`Leases::seen_by`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct Seen {
    /// The machine-scope instances, the identity's own and its repositories'.
    pub(crate) resources: Vec<bosun_api::ResourceView>,
    /// Each item of the identity whose request is not granted, with the instances it waits
    /// for that are full (every one it asks for when none is: it queues behind another
    /// request).
    pub(crate) waiting: Vec<(ItemId, Vec<bosun_api::WaitingFor>)>,
}

/// A journal entry as it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) holder: StoredHolder,
    pub(crate) resources: Vec<String>,
    pub(crate) daemon: StoredKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) shim: Option<StoredKey>,
    pub(crate) granted_ms: i64,
    /// The identity that asked; absent from a journal written before it was recorded, so such
    /// an entry is `busy` to every identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<String>,
}

/// A holder as the journal stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoredHolder {
    Item(String),
    Command(StoredKey),
}

/// A process key as the journal stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredKey {
    pub(crate) pid: u32,
    pub(crate) start: u64,
}

impl From<ProcessKey> for StoredKey {
    fn from(key: ProcessKey) -> Self {
        Self {
            pid: key.pid,
            start: key.start.raw(),
        }
    }
}

impl From<StoredKey> for ProcessKey {
    fn from(key: StoredKey) -> Self {
        Self {
            pid: key.pid,
            start: StartTime::from_raw(key.start),
        }
    }
}

/// The journal file's contents.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    leases: Vec<Stored>,
}

/// This process's key.
fn own_key() -> ProcessKey {
    let pid = std::process::id();
    let start = bosun_proc::start_time(pid)
        .ok()
        .flatten()
        .unwrap_or(StartTime::from_raw(0));
    ProcessKey { pid, start }
}

impl Leases {
    /// The manager of the resources of `config`, journalled to `journal` ([`journal_path`]):
    /// the journal found there is loaded, and an entry is kept only if its shim or its
    /// command's process still runs (E25).
    ///
    /// # Errors
    ///
    /// The resources do not make a lease table (a duplicate instance, a capacity of 0).
    pub(crate) fn new(config: &Config, journal: &Path) -> Result<Self, String> {
        let mut instances = Vec::new();
        let mut table = Vec::new();
        let mut scopes = std::collections::BTreeMap::new();
        for (name, resource) in &config.resources {
            let capacity = usize::try_from(resource.capacity).unwrap_or(usize::MAX);
            scopes.insert(name.clone(), resource.scope);
            let suffixes: Vec<Option<&String>> = match resource.scope {
                Scope::Machine => vec![None],
                Scope::Identity => config.identities.keys().map(Some).collect(),
                Scope::Repository => config.repos.keys().map(Some).collect(),
            };
            for suffix in suffixes {
                let instance = suffix.map_or_else(|| name.clone(), |s| format!("{name}/{s}"));
                table.push(Instance {
                    name: instance.clone(),
                    scope: resource.scope,
                    kind: resource.kind.clone(),
                    capacity,
                    of: suffix.cloned(),
                    probe: resource
                        .probe
                        .clone()
                        .map(|command| (command, resource.probe_timeout)),
                    quarantine_grace: resource.quarantine_grace,
                    adb: resource.adb.clone(),
                });
                instances.push(bosun_core::Resource::new(
                    instance,
                    capacity,
                    resource.scope,
                ));
            }
        }
        let model = bosun_core::Leases::new(instances).map_err(|e| e.to_string())?;
        table.sort_by(|a, b| a.name.cmp(&b.name));
        let this = Self {
            inner: Mutex::new(Inner {
                model,
                granted: Vec::new(),
                waiting: Vec::new(),
                health: Health::default(),
                quarantines: Quarantines::default(),
                quarantine_held: Hold::Free,
                readings: std::collections::BTreeMap::new(),
                hot: std::collections::BTreeMap::new(),
            }),
            scopes,
            instances: table,
            journal: journal.to_owned(),
            quarantine_file: quarantine::quarantine_path(journal),
            daemon: own_key(),
        };
        this.load();
        // After the leases are held again: a blocked instance could not be held again.
        this.load_quarantines();
        Ok(this)
    }

    /// A manager of no resource: it grants nothing, so its journal is never written.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self {
            inner: Mutex::new(Inner {
                model: bosun_core::Leases::new(Vec::new()).expect("an empty table is valid"),
                granted: Vec::new(),
                waiting: Vec::new(),
                health: Health::default(),
                quarantines: Quarantines::default(),
                quarantine_held: Hold::Free,
                readings: std::collections::BTreeMap::new(),
                hot: std::collections::BTreeMap::new(),
            }),
            scopes: std::collections::BTreeMap::new(),
            instances: Vec::new(),
            journal: PathBuf::new(),
            quarantine_file: PathBuf::new(),
            daemon: own_key(),
        }
    }

    /// The names of the resources, as `needs` lists them.
    pub(crate) fn names(&self) -> BTreeSet<String> {
        self.scopes.keys().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loads the journal: each entry whose holder lives is held again; the rest are released.
    fn load(&self) {
        let bytes = match std::fs::read(&self.journal) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                crate::log::log!("bosund: the lease journal {}: {e}", self.journal.display());
                return;
            }
        };
        let journal: Journal = match serde_json::from_slice(&bytes) {
            Ok(journal) => journal,
            Err(e) => {
                // E25: a journal that does not parse is moved aside, never overwritten.
                let aside = corrupt_path(&self.journal);
                // Mutant (`mutant_leases_overwrite_corrupt_journal`): it is not moved aside.
                let moved = if bosun_mutant::mutant!("mutant_leases_overwrite_corrupt_journal") {
                    Ok(())
                } else {
                    move_aside(&self.journal, &aside, &bytes)
                };
                match moved {
                    Ok(()) => crate::log::log!(
                        "bosund: the lease journal {} cannot be read, it is moved to {} and its \
                         leases are dropped: {e}",
                        self.journal.display(),
                        aside.display()
                    ),
                    Err(keep) => crate::log::log!(
                        "bosund: the lease journal {} cannot be read ({e}) nor kept as {}: \
                         {keep}; its leases are dropped",
                        self.journal.display(),
                        aside.display()
                    ),
                }
                Journal::default()
            }
        };
        let now = now_ms();
        let mut inner = self.lock();
        for stored in journal.leases {
            let holder = match &stored.holder {
                StoredHolder::Item(item) => Holder::Item(ItemId::new(item.clone())),
                StoredHolder::Command(key) => Holder::Command((*key).into()),
            };
            let entry = Entry {
                holder: holder.clone(),
                resources: stored.resources.clone(),
                daemon: stored.daemon.into(),
                shim: stored.shim.map(Into::into),
                granted_ms: stored.granted_ms,
                writer: None,
                identity: stored.identity.clone(),
            };
            // Mutant (`mutant_loop_keep_stale_leases`): every entry loaded is kept.
            if !bosun_mutant::mutant!("mutant_loop_keep_stale_leases") && !self.lives(&entry, true)
            {
                crate::log::log!(
                    "bosund: the lease of {holder} on {} is released: its holder is gone",
                    stored.resources.join(", ")
                );
                continue;
            }
            let taken = inner
                .model
                .acquire(holder.clone(), &stored.resources, now)
                .is_ok()
                && {
                    inner.model.serve(now);
                    inner.model.is_granted(&holder)
                };
            if taken {
                inner.granted.push(entry);
            } else {
                inner.model.release(&holder);
                crate::log::log!(
                    "bosund: the journalled lease of {holder} on {} cannot be held again; \
                     it is dropped",
                    stored.resources.join(", ")
                );
            }
        }
        self.save(&inner);
    }

    /// Loads the quarantine file (#206): each quarantine of an instance the configuration has
    /// is set and blocked again; one of an instance it no longer has is logged and kept in the
    /// file. A file that cannot be read fails closed: every probed instance is quarantined.
    /// When its bytes are kept in `<file>.corrupt` the file is written anew; otherwise it is
    /// held, never written over, until a later save can move it aside
    /// ([`Leases::save_quarantines`]).
    fn load_quarantines(&self) {
        let loaded = if bosun_mutant::mutant!("mutant_leases_quarantine_in_lease_journal") {
            // Mutant (`mutant_leases_quarantine_in_lease_journal`): the quarantines are read
            // from the lease journal.
            std::fs::read(&self.journal)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.get("quarantines").cloned())
                .and_then(|q| serde_json::from_value(q).ok())
                .map_or(Loaded::Absent, Loaded::Read)
        } else {
            quarantine::read(&self.quarantine_file)
        };
        let mut inner = self.lock();
        match loaded {
            Loaded::Absent => {}
            Loaded::Read(stored) => {
                for stored in stored {
                    if self.instances.iter().any(|i| i.name == stored.instance) {
                        crate::log::log!(
                            "bosund: resource {} stays quarantined ({}) until an operator \
                             clears it",
                            stored.instance,
                            stored.failure
                        );
                        inner.quarantines.insert(&stored.instance, stored.record());
                        set_blocked(&mut inner, &stored.instance);
                    } else {
                        crate::log::log!(
                            "bosund: the quarantine of resource {} is kept in {}: the \
                             configuration no longer has it",
                            stored.instance,
                            self.quarantine_file.display()
                        );
                        inner.quarantines.keep_orphan(stored);
                    }
                }
            }
            // Mutant (`mutant_leases_corrupt_quarantine_dropped`): no quarantine.
            Loaded::Unreadable { .. }
                if bosun_mutant::mutant!("mutant_leases_corrupt_quarantine_dropped") => {}
            Loaded::Unreadable { kept } => {
                let now = now_ms();
                for instance in self.instances.iter().filter(|i| i.probe.is_some()) {
                    crate::log::log!(
                        "bosund: resource {} is quarantined: the quarantine file {} could not \
                         be read",
                        instance.name,
                        self.quarantine_file.display()
                    );
                    let record = Record {
                        since_ms: now,
                        at_ms: now,
                        item: None,
                        identity: None,
                        detail: quarantine::UNREADABLE_DETAIL.to_owned(),
                        failure: quarantine::UNREADABLE.to_owned(),
                        told: BTreeSet::new(),
                    };
                    inner.quarantines.insert(&instance.name, record);
                    set_blocked(&mut inner, &instance.name);
                }
                if kept {
                    self.save_quarantines(&mut inner);
                } else {
                    // Its bytes are nowhere else: written over, its records would be lost.
                    inner.quarantine_held = Hold::Held { told: false };
                }
            }
        }
    }

    /// Whether `entry`'s holder still lives (E16, E25). A command lives while its process runs.
    /// An item's lives while its shim runs, or, at run time (not `loading`), while this daemon
    /// recorded it. Another daemon that recorded it does not count: at load a recording daemon
    /// that still runs can only be another daemon (after a restart the old one is gone), and
    /// its entries are its own.
    fn lives(&self, entry: &Entry, loading: bool) -> bool {
        match &entry.holder {
            Holder::Command(key) => bosun_proc::is_running(*key),
            Holder::BatchCheck(_) => !loading,
            Holder::Item(_) => {
                // Mutant (`mutant_leases_adopt_running_daemon`): a running recorder keeps it.
                let recorder = if bosun_mutant::mutant!("mutant_leases_adopt_running_daemon") {
                    entry.daemon == self.daemon || bosun_proc::is_running(entry.daemon)
                } else {
                    !loading && entry.daemon == self.daemon
                };
                recorder || entry.shim.is_some_and(bosun_proc::is_running)
            }
        }
    }

    /// The instances `request` names, in the global order.
    fn instances(&self, request: &Request) -> Result<Vec<String>, String> {
        self.instances_of(&request.names, &request.repo, &request.identity)
    }

    /// The instances the plain `names` resolve to for `repo` and `identity`, in the global
    /// order.
    fn instances_of(
        &self,
        names: &[String],
        repo: &str,
        identity: &str,
    ) -> Result<Vec<String>, String> {
        let mut out = BTreeSet::new();
        for name in names {
            let scope = self
                .scopes
                .get(name)
                .ok_or_else(|| format!("unknown resource `{name}`"))?;
            out.insert(match scope {
                Scope::Machine => name.clone(),
                Scope::Identity => format!("{name}/{identity}"),
                Scope::Repository => format!("{name}/{repo}"),
            });
        }
        Ok(out.into_iter().collect())
    }

    /// Of the instances the plain `names` resolve to for `repo` and `identity`, those with a
    /// probe, in the global order. A name no `[resource.<name>]` configures is left out: lint
    /// refuses it, and the claim's request says so.
    pub(crate) fn probed(&self, names: &[String], repo: &str, identity: &str) -> Vec<Probed> {
        let known: Vec<String> = names
            .iter()
            .filter(|n| self.scopes.contains_key(*n))
            .cloned()
            .collect();
        self.instances_of(&known, repo, identity)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|name| {
                let instance = self.instances.iter().find(|i| i.name == name)?;
                let (command, timeout) = instance.probe.clone()?;
                Some(Probed {
                    instance: name,
                    command,
                    timeout,
                })
            })
            .collect()
    }

    /// Whether `identity`'s probe of `instance` is to run at `now_ms` ([`Health::begin`]),
    /// under the lock: a due probe of a failing streak has its next time moved first, so two
    /// loops of one identity never run it at once.
    pub(crate) fn probe_begin(&self, instance: &str, identity: &str, now_ms: i64) -> Check {
        self.lock()
            .health
            .begin(&Key::new(instance, identity), now_ms)
    }

    /// Records the result of `identity`'s probe of `instance` ([`Health::record`]).
    pub(crate) fn probe_record(
        &self,
        instance: &str,
        identity: &str,
        now_ms: i64,
        result: Result<(), String>,
    ) -> Recorded {
        self.lock()
            .health
            .record(&Key::new(instance, identity), now_ms, result)
    }

    /// Whether `identity`'s failing streak of `instance` is to be told now: once per streak.
    pub(crate) fn probe_tell(&self, instance: &str, identity: &str) -> bool {
        self.lock().health.tell(&Key::new(instance, identity))
    }

    /// What keeps `identity`'s cards off `instance` without a probe (#206): its watch or its
    /// quarantine, as `identity` may see it ([`Quarantines::gate`]); else its heat (#11 B), the
    /// same for every identity.
    pub(crate) fn gate(&self, instance: &str, identity: &str) -> Option<Gate> {
        let inner = self.lock();
        inner.quarantines.gate(instance, identity).or_else(|| {
            inner.hot.get(instance).map(|hot| Gate {
                kind: quarantine::GateKind::Hot,
                since_ms: hot.since_ms,
                detail: hot.detail.clone(),
            })
        })
    }

    /// Holds the sampled device `instance` for its heat (#11 B, `Some`) or lets it go (`None`):
    /// while it is hot no one is granted it, its queue keeps its order and its holder keeps it;
    /// once it cools (and no watch or quarantine holds it) the waiters it can serve are granted.
    /// Whether anything changed.
    pub(crate) fn set_hot(&self, instance: &str, hot: Option<Hot>) -> bool {
        let mut inner = self.lock();
        let changed = match hot {
            Some(hot) => inner.hot.insert(instance.to_owned(), hot.clone()) != Some(hot),
            None => inner.hot.remove(instance).is_some(),
        };
        if changed {
            set_blocked(&mut inner, instance);
            self.serve(&mut inner);
        }
        changed
    }

    /// Whether `identity` is to be told of `instance`'s quarantine now: once per quarantine and
    /// identity, never the identity that set it.
    pub(crate) fn quarantine_tell(&self, instance: &str, identity: &str) -> bool {
        self.lock().quarantines.tell(instance, identity)
    }

    /// Ends `instance`'s watch `watch` (its probe passed, or the watch gave up): it is
    /// unblocked and the waiters it can serve are granted. False (nothing changes) when the
    /// instance is not watched by `watch` ([`Quarantines::unwatch`]).
    pub(crate) fn unwatch(&self, instance: &str, watch: &Watch) -> bool {
        let mut inner = self.lock();
        if !inner.quarantines.unwatch(instance, watch) {
            return false;
        }
        set_blocked(&mut inner, instance);
        self.serve(&mut inner);
        true
    }

    /// Quarantines the watched `instance` (#206): its probe did not pass within the grace after
    /// the lease of `watch`'s item ended. It stays blocked and is journalled; the watch's
    /// identity counts as told. `failure` is `detail`'s word class. False (nothing changes) when
    /// it is no longer watched.
    pub(crate) fn quarantine(
        &self,
        instance: &str,
        watch: &Watch,
        at_ms: i64,
        detail: &str,
        failure: &str,
    ) -> bool {
        let mut inner = self.lock();
        let record = Record {
            since_ms: watch.since_ms,
            at_ms,
            item: Some(watch.item.clone()),
            identity: Some(watch.identity.clone()),
            detail: detail.to_owned(),
            failure: failure.to_owned(),
            told: BTreeSet::from([watch.identity.clone()]),
        };
        if !inner.quarantines.quarantine(instance, record) {
            return false;
        }
        self.save_quarantines(&mut inner);
        true
    }

    /// Clears `instance`'s quarantine (#206, `lease.clear`): it is unblocked, the file is
    /// written and the waiters it can serve are granted. Whether it was quarantined; a watched
    /// instance is not cleared (its watch ends by itself within the grace).
    pub(crate) fn clear_quarantine(&self, instance: &str) -> bool {
        let mut inner = self.lock();
        if !inner.quarantines.clear(instance) {
            return false;
        }
        set_blocked(&mut inner, instance);
        // Mutant (`mutant_api_lease_clear_not_saved`): the clear changes memory only.
        if !bosun_mutant::mutant!("mutant_api_lease_clear_not_saved") {
            self.save_quarantines(&mut inner);
        }
        self.serve(&mut inner);
        true
    }

    /// The failing streaks of `identity`'s probes, by instance; never another identity's.
    #[allow(dead_code, reason = "#221 shows them in the API")]
    pub(crate) fn failing_of(&self, identity: &str) -> Vec<(String, Streak)> {
        self.lock().health.failing_of(identity)
    }

    /// Files `request` and resolves when it is granted. Dropping the future withdraws it.
    ///
    /// # Errors
    ///
    /// An unknown resource (one added to the configuration after the daemon started), or a
    /// holder that holds or waits for another set.
    pub(crate) async fn acquire(&self, request: Request) -> Result<(), String> {
        let Some(filed) = self.file(&request)? else {
            return Ok(());
        };
        let mut guard = Withdraw {
            leases: self,
            holder: Some(request.holder.clone()),
        };
        let granted = filed.granted.await;
        guard.holder = None;
        record(&request, &filed.resources, filed.filed_ms, granted).await
    }

    /// Takes a build lease only if it can be granted now, behind any existing waiter.
    /// A drained queue is polled again before the next try.
    pub(crate) fn try_batch_check(
        self: &Arc<Self>,
        repo: &str,
        identity: &str,
        resource: String,
    ) -> Result<Option<BatchLease>, String> {
        let holder = Holder::BatchCheck(repo.to_owned());
        let request = Request {
            holder: holder.clone(),
            names: vec![resource],
            repo: repo.to_owned(),
            identity: identity.to_owned(),
            writer: None,
        };
        let Some(mut filed) = self.file(&request)? else {
            return Ok(None);
        };
        let lease = BatchLease {
            leases: self.clone(),
            holder,
        };
        Ok(filed.granted.try_recv().is_ok().then_some(lease))
    }

    /// Files `request` under the lock: `None` when its holder already holds exactly that set,
    /// else what its grant is awaited on.
    fn file(&self, request: &Request) -> Result<Option<Pending>, String> {
        let resources = self.instances(request)?;
        let holder = request.holder.clone();
        let (grant, granted) = oneshot::channel();
        let filed_ms = now_ms();
        let mut inner = self.lock();
        if let Some(entry) = inner.granted.iter_mut().find(|e| e.holder == holder) {
            if entry.resources == resources {
                // A holder that asks again (a re-attached item after a restart) is now this
                // daemon's: its lease outlives its session's shim, and its release is written
                // to its store.
                // Mutant (`mutant_leases_reask_keeps_old_daemon`): it is not re-stamped.
                if !bosun_mutant::mutant!("mutant_leases_reask_keeps_old_daemon") {
                    let changed = entry.daemon != self.daemon;
                    entry.daemon = self.daemon;
                    if let Some(writer) = &request.writer {
                        entry.writer = Some(writer.clone());
                    }
                    let identity = Some(request.identity.clone());
                    let changed = changed || entry.identity != identity;
                    entry.identity = identity;
                    // The daemon and the identity are journalled; the store is not.
                    if changed {
                        self.save(&inner);
                    }
                }
                return Ok(None);
            }
            return Err(format!(
                "{holder} holds {} and asks for {}",
                entry.resources.join(", "),
                resources.join(", ")
            ));
        }
        inner
            .model
            .acquire(holder.clone(), &resources, filed_ms)
            .map_err(|e| format!("{holder}: {e}"))?;
        inner.waiting.push(Waiter {
            holder,
            resources: resources.clone(),
            writer: request.writer.clone(),
            identity: request.identity.clone(),
            grant,
        });
        self.serve(&mut inner);
        Ok(Some(Pending {
            resources,
            filed_ms,
            granted,
        }))
    }

    /// A `bosun with` command's request, polled: the first call files it, a later one with the
    /// same set only says whether it is granted (`true`). The wait is recorded when it is
    /// granted; the request lasts until [`Leases::release`] or until its process is gone
    /// ([`Leases::release_stale`]).
    ///
    /// # Errors
    ///
    /// An unknown resource, or a holder that holds or waits for another set.
    pub(crate) fn acquire_command(self: &Arc<Self>, request: Request) -> Result<bool, String> {
        let resources = self.instances(&request)?;
        let holder = request.holder.clone();
        {
            let mut inner = self.lock();
            let held = inner
                .granted
                .iter()
                .find(|e| e.holder == holder)
                .map(|e| (true, e.resources.clone()));
            let waits = inner
                .waiting
                .iter()
                .find(|w| w.holder == holder)
                .map(|w| (false, w.resources.clone()));
            if let Some((granted, asked)) = held.or(waits) {
                if asked != resources {
                    return Err(format!(
                        "{holder} {} {} and asks for {}",
                        if granted { "holds" } else { "waits for" },
                        asked.join(", "),
                        resources.join(", ")
                    ));
                }
                if granted {
                    return Ok(true);
                }
            }
            // A quarantined instance is refused (#206), and a request that waits for one is
            // withdrawn first, so it does not stay queued. A watched one is not: it waits.
            if let Some(refusal) = refusal(&inner, &resources, &request.identity) {
                self.release_locked(&mut inner, &holder);
                return Err(refusal);
            }
            if inner.waiting.iter().any(|w| w.holder == holder) {
                return Ok(false);
            }
        }
        let Some(filed) = self.file(&request)? else {
            return Ok(true);
        };
        let granted_now = self.lock().granted.iter().any(|e| e.holder == holder);
        // The grant is awaited apart, as the command polls; a withdrawn request ends the task.
        tokio::spawn(async move {
            let granted = filed.granted.await;
            if granted.is_ok()
                && let Err(e) = record(&request, &filed.resources, filed.filed_ms, granted).await
            {
                crate::log::log!("bosund: {e}");
            }
        });
        Ok(granted_now)
    }

    /// Of `names`: those no `[resource.<name>]` configures, and whether one of the others is
    /// of the repository scope.
    pub(crate) fn check(&self, names: &[String]) -> (Vec<String>, bool) {
        let unknown = names
            .iter()
            .filter(|n| !self.scopes.contains_key(*n))
            .cloned()
            .collect();
        let repository = names
            .iter()
            .any(|n| self.scopes.get(n) == Some(&Scope::Repository));
        (unknown, repository)
    }

    /// Runs the model's attempts, records what it granted and tells their waiters; journals a
    /// change.
    fn serve(&self, inner: &mut Inner) {
        let now = now_ms();
        let granted = inner.model.serve(now);
        if granted.is_empty() {
            return;
        }
        for holder in granted {
            let Some(at) = inner.waiting.iter().position(|w| w.holder == holder) else {
                continue;
            };
            let waiter = inner.waiting.remove(at);
            inner.granted.push(Entry {
                holder,
                resources: waiter.resources,
                daemon: self.daemon,
                shim: None,
                granted_ms: now,
                writer: waiter.writer,
                identity: Some(waiter.identity),
            });
            let _ = waiter.grant.send(now);
        }
        self.save(inner);
    }

    /// Releases what `holder` holds and withdraws its request, under the lock; returns the
    /// released entry.
    fn release_locked(&self, inner: &mut Inner, holder: &Holder) -> Option<Entry> {
        self.release_marking(inner, holder, None).0
    }

    /// [`Self::release_locked`], and with `watch` (`identity`, `now_ms`) for an item: before
    /// the waiters are served, each probed instance it held whose grace is above zero and that
    /// is not watched or quarantined already is marked watched and blocked (#206). Returns the
    /// released entry and those instances with their graces.
    fn release_marking(
        &self,
        inner: &mut Inner,
        holder: &Holder,
        watch: Option<(&str, i64)>,
    ) -> (Option<Entry>, Vec<(Probed, Duration)>) {
        if !inner.model.release(holder) {
            return (None, Vec::new());
        }
        inner.waiting.retain(|w| &w.holder != holder);
        let entry = inner
            .granted
            .iter()
            .position(|e| &e.holder == holder)
            .map(|at| inner.granted.remove(at));
        let mut watched = Vec::new();
        if let (Some((identity, now)), Holder::Item(item), Some(entry)) = (watch, holder, &entry) {
            for name in &entry.resources {
                let Some(instance) = self.instances.iter().find(|i| &i.name == name) else {
                    continue;
                };
                let Some((command, timeout)) = instance.probe.clone() else {
                    continue;
                };
                if instance.quarantine_grace.is_zero() || inner.quarantines.get(name).is_some() {
                    continue;
                }
                inner.quarantines.watch(name, item, identity, now);
                set_blocked(inner, name);
                watched.push((
                    Probed {
                        instance: name.clone(),
                        command,
                        timeout,
                    },
                    instance.quarantine_grace,
                ));
            }
        }
        self.save(inner);
        self.serve(inner);
        (entry, watched)
    }

    /// Releases what `holder` holds, withdraws its request, and records the release; whether
    /// it held or waited for anything.
    pub(crate) async fn release(&self, holder: &Holder) -> bool {
        self.release_with(holder, None).await.0
    }

    /// Releases what the item `holder` of `identity` holds as [`Self::release`] does, and,
    /// under the same lock and before any waiter is served, marks watched from `now_ms` each
    /// probed instance it held whose `quarantine_grace` is above zero and that is not watched
    /// or quarantined already (#206). Returns those instances with their graces: the caller
    /// watches each.
    pub(crate) async fn release_watched(
        &self,
        holder: &Holder,
        identity: &str,
        now_ms: i64,
    ) -> Vec<(Probed, Duration)> {
        self.release_with(holder, Some((identity, now_ms))).await.1
    }

    async fn release_with(
        &self,
        holder: &Holder,
        watch: Option<(&str, i64)>,
    ) -> (bool, Vec<(Probed, Duration)>) {
        let (known, entry, watched) = {
            let mut inner = self.lock();
            let known = inner.granted.iter().any(|e| &e.holder == holder)
                || inner.waiting.iter().any(|w| &w.holder == holder);
            let (entry, watched) = self.release_marking(&mut inner, holder, watch);
            (known, entry, watched)
        };
        if let Some(Entry {
            writer: Some(writer),
            ..
        }) = entry
        {
            let write = Write::LeaseReleased {
                holder: holder.label(),
                at_ms: now_ms(),
            };
            if let Err(e) = writer.write(vec![write]).await {
                crate::log::log!("bosund: the release of {holder}'s lease cannot be stored: {e}");
            }
        }
        (known, watched)
    }

    /// Records `shim` as the session shim of `holder`'s lease (E16: the lease lives while the
    /// shim does, whatever became of the daemon), or clears it (`None`); journalled. Nothing
    /// happens when `holder` holds no lease.
    pub(crate) fn set_shim(&self, holder: &Holder, shim: Option<ProcessKey>) {
        let mut inner = self.lock();
        let Some(entry) = inner.granted.iter_mut().find(|e| &e.holder == holder) else {
            return;
        };
        if entry.shim == shim {
            return;
        }
        entry.shim = shim;
        self.save(&inner);
    }

    /// The processes the leases name, of every identity: each `bosun with` command that holds
    /// or waits for a lease, and each session shim a lease lives by. The process sweep spares
    /// them and what descends from them.
    pub(crate) fn processes(&self) -> Vec<ProcessKey> {
        let inner = self.lock();
        let commands = |holder: &Holder| match holder {
            Holder::Command(key) => Some(*key),
            Holder::Item(_) | Holder::BatchCheck(_) => None,
        };
        inner
            .granted
            .iter()
            .flat_map(|e| [commands(&e.holder), e.shim])
            .chain(inner.waiting.iter().map(|w| commands(&w.holder)))
            .flatten()
            .collect()
    }

    /// Releases every lease whose holder is gone (E16), and withdraws the request of a
    /// command whose process is gone; returns those holders.
    pub(crate) fn release_stale(&self) -> Vec<Holder> {
        let mut inner = self.lock();
        let mut dead: Vec<Holder> = inner
            .granted
            .iter()
            .filter(|e| !self.lives(e, false))
            .map(|e| e.holder.clone())
            .collect();
        dead.extend(
            inner
                .waiting
                .iter()
                .filter(
                    |w| matches!(w.holder, Holder::Command(key) if !bosun_proc::is_running(key)),
                )
                .map(|w| w.holder.clone()),
        );
        for holder in &dead {
            crate::log::log!("bosund: the lease of {holder} is released: its holder is gone");
            self.release_locked(&mut inner, holder);
        }
        dead
    }

    /// What `identity`, whose repositories are `repos`, may see of the leases, read under the
    /// lock: its instances with their holders and waiting counts, and its items' requests that
    /// wait. A holder is named only to the identity that asked for its lease; to any other it
    /// is `busy` (#8: "busy" is all one identity learns of another).
    pub(crate) fn seen_by(&self, identity: &str, repos: &[String]) -> Seen {
        let inner = self.lock();
        let holders = |instance: &str| -> Vec<String> {
            inner
                .granted
                .iter()
                .filter(|e| e.resources.iter().any(|r| r == instance))
                .map(|e| shown(e, identity))
                .collect()
        };
        let resources = self
            .instances
            .iter()
            .filter(|i| match (i.scope, &i.of) {
                (Scope::Machine, _) => true,
                (Scope::Identity, Some(of)) => of == identity,
                (Scope::Repository, Some(of)) => repos.contains(of),
                (_, None) => false,
            })
            .map(|i| bosun_api::ResourceView {
                name: i.name.clone(),
                kind: i.kind.clone(),
                capacity: i.capacity as u64,
                scope: scope_name(i.scope).to_owned(),
                holders: holders(&i.name),
                waiting: inner.model.queue(&i.name).count() as u64,
                quarantine: inner.quarantines.view(&i.name, identity),
                reading: inner.readings.get(&i.name).cloned(),
                hot: inner.hot.get(&i.name).map(|hot| hot.detail.clone()),
            })
            .collect();
        let gated = |instance: &str| -> Option<String> {
            match inner.quarantines.get(instance) {
                Some(quarantine::State::Watched { .. }) => Some("watched".to_owned()),
                Some(quarantine::State::Quarantined(_)) => Some("quarantined".to_owned()),
                // A hot device (#11 B) is full as a watched one is: no one is granted it.
                None => inner.hot.contains_key(instance).then(|| "hot".to_owned()),
            }
        };
        let waiting = inner
            .waiting
            .iter()
            .filter(|w| w.identity == identity)
            .filter_map(|w| {
                let Holder::Item(item) = &w.holder else {
                    return None;
                };
                let asked: Vec<bosun_api::WaitingFor> = w
                    .resources
                    .iter()
                    .map(|r| bosun_api::WaitingFor {
                        resource: r.clone(),
                        holders: holders(r),
                        quarantine: gated(r),
                    })
                    .collect();
                // A watched or quarantined instance (#206) is full: no one is granted it.
                let full: Vec<bosun_api::WaitingFor> = asked
                    .iter()
                    .filter(|r| {
                        let capacity = inner.model.resource(&r.resource).map_or(1, |x| x.capacity);
                        r.quarantine.is_some() || r.holders.len() >= capacity
                    })
                    .cloned()
                    .collect();
                Some((item.clone(), if full.is_empty() { asked } else { full }))
            })
            .collect();
        Seen { resources, waiting }
    }

    /// The instances with an `[resource.<name>.adb]` table (#11 B), in the global order: the
    /// devices the sampler ([`crate::devices`]) samples while an item holds them.
    pub(crate) fn sampled(&self) -> Vec<(String, bosun_config::AdbDevice)> {
        self.instances
            .iter()
            .filter_map(|i| i.adb.clone().map(|adb| (i.name.clone(), adb)))
            .collect()
    }

    /// The items that hold a granted lease on `instance`, each with the identity that asked.
    /// A command's lease (`bosun with`) and an entry of an old journal with no identity are
    /// left out: neither starts a device's sampling.
    pub(crate) fn item_holders(&self, instance: &str) -> Vec<(ItemId, String)> {
        self.lock()
            .granted
            .iter()
            .filter(|e| e.resources.iter().any(|r| r == instance))
            .filter_map(|e| Some((e.holder.item()?, e.identity.clone()?)))
            .collect()
    }

    /// Keeps `reading` as the last of the sampled device `instance` (#11 B): `lease.list`
    /// shows it to every identity that sees the instance ([`Leases::seen_by`]).
    pub(crate) fn set_reading(&self, instance: &str, reading: bosun_api::DeviceReadingView) {
        self.lock().readings.insert(instance.to_owned(), reading);
    }

    /// The items that hold a granted lease or are waiting for one.
    pub(crate) fn cleanup_items(&self, identity: &str) -> BTreeSet<ItemId> {
        Self::cleanup_holders(&self.lock(), identity)
            .cloned()
            .collect()
    }

    /// Prevent a request or a grant for this item from crossing the cleanup removal.
    #[cfg(windows)]
    pub(crate) fn with_cleanup_unleased<T>(
        &self,
        identity: &str,
        item: &ItemId,
        remove: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self.lock();
        (!Self::cleanup_holders(&state, identity).any(|holder| holder == item)).then(remove)
    }

    fn cleanup_holders<'a>(state: &'a Inner, identity: &str) -> impl Iterator<Item = &'a ItemId> {
        state
            .granted
            .iter()
            .filter(move |entry| {
                entry
                    .identity
                    .as_deref()
                    .is_none_or(|name| name == identity)
            })
            .filter_map(|entry| entry.holder.item_ref())
            .chain(
                state
                    .waiting
                    .iter()
                    .filter(move |request| request.identity == identity)
                    .filter_map(|request| request.holder.item_ref()),
            )
    }

    /// The resource instances `holder` holds by a granted lease.
    #[cfg(test)]
    pub(crate) fn holds(&self, holder: &Holder) -> Vec<String> {
        self.lock()
            .granted
            .iter()
            .find(|e| &e.holder == holder)
            .map_or_default(|e| e.resources.clone())
    }

    /// `holder` has a request waiting.
    #[cfg(test)]
    pub(crate) fn is_waiting(&self, holder: &Holder) -> bool {
        self.lock().waiting.iter().any(|w| &w.holder == holder)
    }

    /// The journal file.
    #[cfg(test)]
    pub(crate) fn journal(&self) -> &Path {
        &self.journal
    }

    /// Writes the live leases to the journal: a temporary file renamed over it.
    fn save(&self, inner: &Inner) {
        let journal = Journal {
            leases: inner
                .granted
                .iter()
                .filter_map(|e| {
                    let holder = match &e.holder {
                        Holder::Item(item) => StoredHolder::Item(item.0.clone()),
                        Holder::Command(key) => StoredHolder::Command((*key).into()),
                        Holder::BatchCheck(_) => return None,
                    };
                    Some(Stored {
                        holder,
                        resources: e.resources.clone(),
                        daemon: e.daemon.into(),
                        shim: e.shim.map(Into::into),
                        granted_ms: e.granted_ms,
                        identity: e.identity.clone(),
                    })
                })
                .collect(),
        };
        let written = if bosun_mutant::mutant!("mutant_leases_quarantine_in_lease_journal") {
            // Mutant (`mutant_leases_quarantine_in_lease_journal`): the quarantines go into the
            // lease journal.
            let mut value = serde_json::to_value(&journal).unwrap_or_default();
            value["quarantines"] =
                serde_json::to_value(inner.quarantines.stored()).unwrap_or_default();
            write_journal(&self.journal, &value)
        } else {
            write_journal(&self.journal, &journal)
        };
        if let Err(e) = written {
            crate::log::log!(
                "bosund: the lease journal {} cannot be written: {e}",
                self.journal.display()
            );
        }
    }

    /// Writes the quarantines to their file (#206), as the journal is written. While the file
    /// is held (it could not be read, and its bytes are nowhere else) it is first renamed to
    /// `<file>.corrupt`; a file gone ends the hold too, though it is not said moved
    /// ([`released`]). Until that rename succeeds nothing is written: the quarantines are kept
    /// in memory, logged once per hold.
    fn save_quarantines(&self, inner: &mut Inner) {
        if bosun_mutant::mutant!("mutant_leases_quarantine_in_lease_journal") {
            self.save(inner);
            return;
        }
        // Mutant (`mutant_leases_unreadable_quarantine_overwritten`): the hold is ignored.
        if let Hold::Held { told } = inner.quarantine_held
            && !bosun_mutant::mutant!("mutant_leases_unreadable_quarantine_overwritten")
        {
            let aside = corrupt_path(&self.quarantine_file);
            let renamed = std::fs::rename(&self.quarantine_file, &aside);
            match renamed {
                Err(ref e) if e.kind() != std::io::ErrorKind::NotFound => {
                    if !told {
                        crate::log::log!(
                            "bosund: the quarantine file {} is not written: it could not be read \
                             and cannot be moved aside yet ({e}); the quarantines are kept in \
                             memory",
                            self.quarantine_file.display()
                        );
                        inner.quarantine_held = Hold::Held { told: true };
                    }
                    return;
                }
                _ => {
                    crate::log::log!("{}", released(&self.quarantine_file, &aside, &renamed));
                    inner.quarantine_held = Hold::Free;
                }
            }
        }
        if let Err(e) = write_journal(&self.quarantine_file, &inner.quarantines.file()) {
            crate::log::log!(
                "bosund: the quarantine file {} cannot be written: {e}",
                self.quarantine_file.display()
            );
        }
    }

    /// The quarantine file.
    #[cfg(test)]
    pub(crate) fn quarantine_file(&self) -> &Path {
        &self.quarantine_file
    }
}

/// Why `identity` is refused `resources` (#206): the first quarantined one, since when, and
/// why, as `identity` may see it ([`Quarantines::quarantined`]). `None` when none is (a watched
/// one is not refused: its request waits).
fn refusal(inner: &Inner, resources: &[String], identity: &str) -> Option<String> {
    if bosun_mutant::mutant!("mutant_api_lease_acquire_ignores_quarantine") {
        // Mutant (`mutant_api_lease_acquire_ignores_quarantine`): the check is skipped.
        return None;
    }
    resources.iter().find_map(|instance| {
        let (since_ms, shown) = inner.quarantines.quarantined(instance, identity)?;
        Some(format!(
            "resource {instance} is quarantined since {} ({shown}); an operator clears it with \
             `bosun lease clear {instance}`",
            crate::log::timestamp(since_ms)
        ))
    })
}

/// Blocks `instance` in `inner`'s model while any gate holds it, and unblocks it when none
/// does: watched or quarantined (#206), or hot (#11 B). So a watch that ends or a quarantine
/// cleared on a hot device leaves it blocked, and a device that cools while quarantined stays
/// blocked. The caller serves the waiters after an unblock.
fn set_blocked(inner: &mut Inner, instance: &str) {
    // Mutant (`mutant_leases_quarantine_not_blocked`): the instance is never blocked.
    let gated = inner.quarantines.get(instance).is_some()
        && !bosun_mutant::mutant!("mutant_leases_quarantine_not_blocked");
    // Mutant (`mutant_leases_hot_still_grants`): a hot instance is not blocked.
    let hot = inner.hot.contains_key(instance)
        && !bosun_mutant::mutant!("mutant_leases_hot_still_grants");
    inner.model.block(instance, gated || hot);
}

/// Moves a file that does not parse, `path` with `bytes`, to `aside`: a rename, or a copy when
/// the rename is refused (the file open elsewhere).
pub(crate) fn move_aside(path: &Path, aside: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::rename(path, aside).or_else(|_| std::fs::write(aside, bytes))
}

/// Writes `journal` to `path` (the lease journal, the quarantine file): a temporary file,
/// synced, renamed over it.
fn write_journal(path: &Path, journal: &impl Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(journal).map_err(std::io::Error::other)?;
    let temp = path.with_extension("json.saving");
    {
        use std::io::Write as _;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        // On disk before the rename, so a power cut leaves the old journal or the new one,
        // never an empty or torn one. No test covers it: a power cut cannot be simulated here.
        file.sync_all()?;
    }
    // On Windows a rename over a file being read is refused for a moment. The retries run
    // under the manager's lock, for at most half a second, as they always did.
    let mut tries = 0;
    loop {
        match std::fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(_) if tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The holder of `entry` as `identity` sees it: `item <id>` or `bosun with <pid>` when that
/// identity asked for the lease, else `busy`.
fn shown(entry: &Entry, identity: &str) -> String {
    // Mutant (`mutant_api_lease_holder_across_identities`): every holder is named.
    let own = bosun_mutant::mutant!("mutant_api_lease_holder_across_identities")
        || entry.identity.as_deref() == Some(identity);
    if !own {
        return bosun_api::BUSY.to_owned();
    }
    match &entry.holder {
        Holder::Item(item) => format!("item {item}"),
        Holder::Command(key) => format!("bosun with {}", key.pid),
        Holder::BatchCheck(_) => entry.holder.label(),
    }
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Machine => "machine",
        Scope::Identity => "identity",
        Scope::Repository => "repository",
    }
}

/// What the items of `served`'s identity wait for (`status.overview`, `item.get`): for each
/// item whose request is not granted, the full instances it waits for, with their holders as
/// the identity may see them. One read of the lease manager, under its lock.
pub(crate) fn waits_of(state: &State, served: &Served) -> Vec<(ItemId, Vec<WaitingFor>)> {
    if bosun_mutant::mutant!("mutant_api_wait_unnamed") {
        // Mutant (`mutant_api_wait_unnamed`): what an item waits for is left out.
        return Vec::new();
    }
    state
        .leases
        .seen_by(&served.name, &served.repo_names())
        .waiting
}

/// What `item` waits for in `waits` ([`waits_of`]); empty when it waits for nothing.
pub(crate) fn waiting_in(waits: &[(ItemId, Vec<WaitingFor>)], item: &ItemId) -> Vec<WaitingFor> {
    waits
        .iter()
        .find(|(id, _)| id == item)
        .map_or_else(Vec::new, |(_, waits)| waits.clone())
}

/// What item `item` of `served`'s identity waits for ([`waits_of`]).
pub(crate) fn waiting_of(state: &State, served: &Served, item: &ItemId) -> Vec<WaitingFor> {
    waiting_in(&waits_of(state, served), item)
}

/// Where a journal that does not parse is moved: `<journal>.corrupt`.
pub(crate) fn corrupt_path(journal: &Path) -> PathBuf {
    let mut name = journal.as_os_str().to_owned();
    name.push(".corrupt");
    PathBuf::from(name)
}

/// The line said when the hold of the quarantine file `file` ends, by how its rename to
/// `aside` went: moved, or gone (`NotFound`: there was nothing to move).
fn released(file: &Path, aside: &Path, renamed: &std::io::Result<()>) -> String {
    let gone = matches!(renamed, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    // Mutant (`mutant_leases_quarantine_gone_said_moved`): a file gone is said moved.
    if gone && !bosun_mutant::mutant!("mutant_leases_quarantine_gone_said_moved") {
        format!(
            "bosund: the quarantine file {} is gone, there is nothing to move aside; the \
             quarantines are written again",
            file.display()
        )
    } else {
        format!(
            "bosund: the quarantine file {} is moved to {}; the quarantines are written again",
            file.display(),
            aside.display()
        )
    }
}

/// The holder of the running process `pid`; refused when it is not running.
fn command(pid: u32) -> Result<Holder, ErrorObject> {
    match bosun_proc::start_time(pid) {
        Ok(Some(start)) => Ok(Holder::Command(ProcessKey { pid, start })),
        _ => Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!("no process {pid} is running"),
        )),
    }
}

/// The `lease.*` methods (#8): a `bosun with` command's leases. The operator token is checked
/// before anything else; then the leases of every process that is gone are released, so a
/// command that died does not block the next one until a loop ticks.
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    let leases = &state.leases;
    match name {
        method::LeaseAcquire::NAME => {
            call::<method::LeaseAcquire, _, _>(p, |p| async move {
                if !bosun_mutant::mutant!("mutant_api_lease_without_operator") {
                    // Mutant (`mutant_api_lease_without_operator`): the token is not checked.
                    state.control.authorize(&p.operator)?;
                }
                leases.release_stale();
                let served = state.identity(&p.identity)?;
                let (unknown, repository) = leases.check(&p.resources);
                let refuse = |message: String| ErrorObject::new(code::INVALID_PARAMS, message);
                if p.resources.is_empty() {
                    return Err(refuse("no resource is named".to_owned()));
                }
                if !unknown.is_empty() {
                    return Err(refuse(format!("no resource named {}", unknown.join(", "))));
                }
                if let Some(repo) = &p.repo
                    && !served.repos.snapshot().list.iter().any(|(n, _)| n == repo)
                {
                    return Err(refuse(format!(
                        "identity {} has no repository named {repo:?}",
                        served.name
                    )));
                }
                if repository && p.repo.is_none() {
                    return Err(refuse(
                        "a repository-scope resource needs the repository (`repo`)".to_owned(),
                    ));
                }
                let holder = command(p.pid)?;
                if bosun_mutant::mutant!("mutant_api_lease_acquire_always_grants") {
                    // Mutant (`mutant_api_lease_acquire_always_grants`): the manager is not asked.
                    return Ok(AcquireResult { granted: true });
                }
                let request = Request {
                    holder,
                    names: p.resources.clone(),
                    repo: p.repo.clone().unwrap_or_default(),
                    identity: served.name.clone(),
                    writer: Some(served.store.writer().clone()),
                };
                let granted = leases.acquire_command(request).map_err(failed)?;
                Ok(AcquireResult { granted })
            })
            .await
        }
        method::LeaseRelease::NAME => {
            call::<method::LeaseRelease, _, _>(p, |p| async move {
                if !bosun_mutant::mutant!("mutant_api_lease_without_operator") {
                    state.control.authorize(&p.operator)?;
                }
                leases.release_stale();
                // A process that is gone was released above.
                let released = match command(p.pid) {
                    Ok(holder) => leases.release(&holder).await,
                    Err(_) => false,
                };
                Ok(ReleaseResult { released })
            })
            .await
        }
        method::LeaseClear::NAME => {
            call::<method::LeaseClear, _, _>(p, |p| async move {
                // Mutant (`mutant_api_lease_clear_without_operator`): the token is not checked.
                if !bosun_mutant::mutant!("mutant_api_lease_clear_without_operator") {
                    state.control.authorize(&p.operator)?;
                }
                let served = state.identity(&p.identity)?;
                // An identity cannot clear what it cannot lease.
                let seen = leases.seen_by(&served.name, &served.repo_names());
                if !seen.resources.iter().any(|r| r.name == p.resource) {
                    return Err(ErrorObject::new(
                        code::INVALID_PARAMS,
                        format!(
                            "no resource instance named {:?} for identity {}",
                            p.resource, served.name
                        ),
                    ));
                }
                let cleared = leases.clear_quarantine(&p.resource);
                if cleared {
                    crate::log::log!(
                        "bosund: resource {}: its quarantine is cleared by the operator \
                         (identity {})",
                        p.resource,
                        served.name
                    );
                }
                Ok(ClearResult { cleared })
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

/// A request filed and not granted yet.
struct Pending {
    /// Its resource instances, in the global order.
    resources: Vec<String>,
    filed_ms: i64,
    /// Resolves with the grant's time; fails when the request is withdrawn.
    granted: oneshot::Receiver<i64>,
}

/// Writes the wait of `request`, granted (or withdrawn) as `granted` says, to its store: one
/// row per resource.
async fn record(
    request: &Request,
    resources: &[String],
    filed_ms: i64,
    granted: Result<i64, oneshot::error::RecvError>,
) -> Result<(), String> {
    let holder = &request.holder;
    let granted_ms = granted.map_err(|_| format!("the request of {holder} was dropped"))?;
    if let Some(writer) = &request.writer {
        let label = holder.label();
        let mut writes = Vec::new();
        for resource in resources {
            writes.push(Write::LeaseFiled {
                item: holder.item(),
                holder: label.clone(),
                resource: resource.clone(),
                filed_ms,
            });
            writes.push(Write::LeaseGranted {
                holder: label.clone(),
                resource: resource.clone(),
                filed_ms,
                at_ms: granted_ms,
            });
        }
        if let Err(e) = writer.write(writes).await {
            crate::log::log!("bosund: the lease wait of {holder} cannot be stored: {e}");
        }
    }
    Ok(())
}

/// Withdraws a request whose `acquire` future was dropped before it was granted.
struct Withdraw<'a> {
    leases: &'a Leases,
    holder: Option<Holder>,
}

/// A lease held by one check. Its contained process is dropped before this guard.
pub(crate) struct BatchLease {
    leases: Arc<Leases>,
    holder: Holder,
}

impl Drop for BatchLease {
    fn drop(&mut self) {
        let mut inner = self.leases.lock();
        self.leases.release_locked(&mut inner, &self.holder);
    }
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        if let Some(holder) = self.holder.take() {
            let mut inner = self.leases.lock();
            self.leases.release_locked(&mut inner, &holder);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    const NONE: [&str; 0] = [];

    /// #284: the end of a quarantine file's hold says "moved" only when the rename moved it,
    /// and "gone" when there was no file (`mutant_leases_quarantine_gone_said_moved` says a gone
    /// file moved).
    #[test]
    fn a_quarantine_file_gone_is_not_said_moved() {
        let file = Path::new("state").join("quarantines.json");
        let aside = corrupt_path(&file);
        let moved = released(&file, &aside, &Ok(()));
        assert!(moved.contains("is moved to"), "{moved}");
        assert!(moved.contains(&aside.display().to_string()), "{moved}");
        let gone = released(&file, &aside, &Err(std::io::ErrorKind::NotFound.into()));
        assert!(gone.contains("is gone"), "{gone}");
        assert!(!gone.contains("moved to"), "{gone}");
    }

    /// A configuration of one identity and one repository with `resources` (TOML).
    fn config(dir: &Path, resources: &str) -> Config {
        for sub in ["claude", "db", "gh", "repo"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            format!(
                "[identity.test]\n\
                 claude_config_dir = '{claude}'\n\
                 database = '{db}'\n\
                 github_login = 'synthetic-login'\n\
                 gh_config_dir = '{gh}'\n\n\
                 [repo.demo]\n\
                 path = '{repo}'\n\
                 identity = 'test'\n\n\
                 {resources}",
                claude = dir.join("claude").display(),
                db = dir.join("db").join("bosun.db").display(),
                gh = dir.join("gh").display(),
                repo = dir.join("repo").display(),
            ),
        )
        .unwrap();
        bosun_config::load(&path, &bosun_config::SystemProbe::new()).unwrap()
    }

    fn request(holder: &Holder, names: &[&str]) -> Request {
        Request {
            holder: holder.clone(),
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            repo: "demo".to_owned(),
            identity: "test".to_owned(),
            writer: None,
        }
    }

    /// The journal's entries as (holder label, resources).
    fn journalled(path: &Path) -> Vec<(String, Vec<String>)> {
        let journal: Journal =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        journal
            .leases
            .into_iter()
            .map(|s| {
                let holder = match s.holder {
                    StoredHolder::Item(item) => format!("item {item}"),
                    StoredHolder::Command(key) => format!("command {}", key.pid),
                };
                (holder, s.resources)
            })
            .collect()
    }

    fn entry(label: &str, resources: &[&str]) -> (String, Vec<String>) {
        (
            label.to_owned(),
            resources.iter().map(|r| (*r).to_owned()).collect(),
        )
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    /// The journal of a daemon whose operator token is `<dir>/bosun.token`.
    fn journal_at(dir: &Path) -> PathBuf {
        journal_path(&dir.join("bosun.token"))
    }

    /// This process's key, as the journal stores it.
    fn me() -> StoredKey {
        let pid = std::process::id();
        let start = bosun_proc::start_time(pid).unwrap().unwrap().raw();
        StoredKey { pid, start }
    }

    /// The journal's entries as stored.
    fn stored(path: &Path) -> Vec<Stored> {
        let journal: Journal =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        journal.leases
    }

    /// `holder`'s request is granted within 5 s.
    async fn granted_at_once(leases: &Leases, holder: &Holder, names: &[&str]) {
        tokio::time::timeout(
            Duration::from_secs(5),
            leases.acquire(request(holder, names)),
        )
        .await
        .unwrap_or_else(|_| panic!("{holder} was not granted {names:?} at once"))
        .unwrap();
    }

    /// Two daemons of one user on two endpoints: their operator tokens share a directory, their
    /// lease journals do not (E25), so each is granted the same machine resource and journals
    /// only its own lease. `mutant_leases_one_journal_per_directory` names one journal for both.
    #[tokio::test]
    async fn two_daemons_on_two_endpoints_keep_two_journals() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "[resource.a]\nkind = 'device'\n");
        let tokens = dir.path().join("operator");
        let (one, two) = (
            journal_path(&tokens.join("one.token")),
            journal_path(&tokens.join("two.token")),
        );
        assert_ne!(one, two);
        assert_eq!(one.parent(), Some(tokens.as_path()));
        assert_eq!(two.parent(), Some(tokens.as_path()));
        assert_eq!(
            journal_path(Path::new("x/bosun.sock.operator")),
            Path::new("x/bosun.sock.leases.json")
        );

        let first = Leases::new(&config, &one).unwrap();
        let holder_one = Holder::Item(ItemId::new("demo#1"));
        granted_at_once(&first, &holder_one, &["a"]).await;

        let second = Leases::new(&config, &two).unwrap();
        let holder_two = Holder::Item(ItemId::new("demo#2"));
        granted_at_once(&second, &holder_two, &["a"]).await;

        assert_eq!(journalled(&one), [entry("item demo#1", &["a"])]);
        assert_eq!(journalled(&two), [entry("item demo#2", &["a"])]);
        assert_eq!(first.holds(&holder_one), ["a"]);
    }

    /// A journal entry recorded by another daemon that still runs (a child of the test stands
    /// in for it) and with no shim is not adopted (E25): the new manager does not hold it, and
    /// another holder is granted the resource at once. `mutant_leases_adopt_running_daemon`
    /// keeps the entry while its recorder runs, so the request waits.
    #[tokio::test]
    async fn an_entry_of_another_running_daemon_is_not_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "[resource.a]\nkind = 'device'\n");
        let state = dir.path().join("state");
        // A process that runs until its stdin closes: `git hash-object --stdin`.
        let mut child = std::process::Command::new("git")
            .args(["hash-object", "--stdin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let other = ProcessKey {
            pid: child.id(),
            start: bosun_proc::start_time(child.id()).unwrap().unwrap(),
        };
        assert!(bosun_proc::is_running(other));
        let journal = Journal {
            leases: vec![Stored {
                holder: StoredHolder::Item("demo#1".to_owned()),
                resources: vec!["a".to_owned()],
                daemon: other.into(),
                shim: None,
                granted_ms: 1,
                identity: None,
            }],
        };
        write_journal(&journal_at(&state), &journal).unwrap();

        let leases = Leases::new(&config, &journal_at(&state)).unwrap();
        let theirs = Holder::Item(ItemId::new("demo#1"));
        let mine = Holder::Item(ItemId::new("demo#2"));
        let held = leases.holds(&theirs);
        let asked = tokio::time::timeout(
            Duration::from_secs(2),
            leases.acquire(request(&mine, &["a"])),
        )
        .await;

        // The child exits when its stdin closes; it is reaped (and killed if it lingers).
        drop(child.stdin.take());
        if tokio::time::timeout(Duration::from_secs(10), async {
            while child.try_wait().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_err()
        {
            let _ = child.kill();
        }
        let _ = child.wait();

        assert_eq!(held, NONE);
        asked
            .expect("the resource is held for another daemon")
            .unwrap();
        assert_eq!(leases.holds(&mine), ["a"]);
        assert_eq!(journalled(leases.journal()), [entry("item demo#2", &["a"])]);
    }

    /// After a restart an item's entry is kept because its shim runs; its re-attached session
    /// asks again for the same set and is granted at once. Its entry is re-stamped with this
    /// daemon, so when the session's shim ends the lease stays. `mutant_leases_reask_keeps_old_
    /// daemon` leaves the dead daemon's key: the next tick releases the lease.
    #[tokio::test]
    async fn a_holder_that_asks_again_after_a_restart_keeps_its_lease_when_its_shim_ends() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "[resource.a]\nkind = 'device'\n");
        let state = dir.path().join("state");
        let me = me();
        // This pid with another start time: the daemon that recorded it, gone.
        let gone = StoredKey {
            pid: me.pid,
            start: me.start.wrapping_add(1),
        };
        let journal = Journal {
            leases: vec![Stored {
                holder: StoredHolder::Item("demo#1".to_owned()),
                resources: vec!["a".to_owned()],
                daemon: gone,
                shim: Some(me),
                granted_ms: 1,
                identity: None,
            }],
        };
        write_journal(&journal_at(&state), &journal).unwrap();

        let leases = Leases::new(&config, &journal_at(&state)).unwrap();
        let item = Holder::Item(ItemId::new("demo#1"));
        assert_eq!(leases.holds(&item), ["a"]);
        granted_at_once(&leases, &item, &["a"]).await;
        leases.set_shim(&item, None);

        assert_eq!(leases.release_stale(), []);
        assert_eq!(leases.holds(&item), ["a"]);
        let entries = stored(leases.journal());
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].daemon, me);
        assert_eq!(entries[0].shim, None);
    }

    /// A journal that does not parse is moved to `<journal>.corrupt` with its bytes as they
    /// were (E25); the journal becomes a valid empty one and the manager holds nothing.
    /// `mutant_leases_overwrite_corrupt_journal` writes the empty journal over it.
    #[tokio::test]
    async fn a_journal_that_does_not_parse_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "[resource.a]\nkind = 'device'\n");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let path = journal_at(&state);
        let bad = br#"{"leases": [ {"holder": "#;
        std::fs::write(&path, bad).unwrap();
        // An older `.corrupt` is replaced.
        let aside = corrupt_path(&path);
        assert_eq!(
            aside.file_name().unwrap(),
            std::ffi::OsStr::new("bosun.leases.json.corrupt")
        );
        std::fs::write(&aside, b"older").unwrap();

        let leases = Leases::new(&config, &path).unwrap();
        assert_eq!(std::fs::read(&aside).unwrap(), bad);
        assert_eq!(stored(&path), []);
        let holder = Holder::Item(ItemId::new("demo#1"));
        assert_eq!(leases.holds(&holder), NONE);
        granted_at_once(&leases, &holder, &["a"]).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_waits_for_its_whole_set_and_is_served_in_arrival_order() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(
            dir.path(),
            "[resource.a]\nkind = 'device'\n\n[resource.b]\nkind = 'device'\n",
        );
        let state = dir.path().join("state");
        let leases = Arc::new(Leases::new(&config, &journal_at(&state)).unwrap());
        let journal = leases.journal().to_owned();
        let (first, second, third, fourth) = (
            Holder::Item(ItemId::new("demo#1")),
            Holder::Item(ItemId::new("demo#2")),
            Holder::Item(ItemId::new("demo#3")),
            Holder::Item(ItemId::new("demo#4")),
        );

        leases.acquire(request(&first, &["a"])).await.unwrap();
        assert_eq!(leases.holds(&first), ["a"]);
        assert_eq!(journalled(&journal), [entry("item demo#1", &["a"])]);

        // The second asks for both: `b` is free, `a` is not, and it holds neither meanwhile.
        let wait_second = tokio::spawn({
            let (leases, second) = (leases.clone(), second.clone());
            async move { leases.acquire(request(&second, &["b", "a"])).await }
        });
        settle().await;
        assert!(leases.is_waiting(&second));
        assert_eq!(leases.holds(&second), NONE);
        assert_eq!(journalled(&journal), [entry("item demo#1", &["a"])]);

        // The third asks for `a` after the second: it queues behind it.
        let wait_third = tokio::spawn({
            let (leases, third) = (leases.clone(), third.clone());
            async move { leases.acquire(request(&third, &["a"])).await }
        });
        settle().await;
        assert!(leases.is_waiting(&third));

        // A fourth asks for `b` and gives up: its request is withdrawn with its future.
        {
            let gave_up = tokio::time::timeout(
                Duration::from_millis(100),
                leases.acquire(request(&fourth, &["b"])),
            )
            .await;
            assert!(gave_up.is_err(), "the fourth was granted: {gave_up:?}");
        }
        assert!(!leases.is_waiting(&fourth));
        assert_eq!(leases.holds(&fourth), NONE);

        // The first releases: the second gets both; the third still waits.
        leases.release(&first).await;
        wait_second.await.unwrap().unwrap();
        assert_eq!(leases.holds(&second), ["a", "b"]);
        assert!(leases.is_waiting(&third));
        assert_eq!(journalled(&journal), [entry("item demo#2", &["a", "b"])]);

        // Asking again for the same set is granted at once.
        leases.acquire(request(&second, &["a", "b"])).await.unwrap();

        leases.release(&second).await;
        wait_third.await.unwrap().unwrap();
        assert_eq!(leases.holds(&third), ["a"]);
        assert_eq!(journalled(&journal), [entry("item demo#3", &["a"])]);

        leases.release(&third).await;
        assert_eq!(journalled(&journal), []);
    }

    /// `[resource.rig]`, probed, machine-wide, with the default grace.
    const RIG: &str = "[resource.rig]\nkind = 'device'\nprobe = 'true'\n";

    /// Quarantines `rig` as a watch does: item `demo#1` of identity `test` holds it, its lease
    /// ends (the instance is watched), and its probe failed past the grace with `exit 1: no
    /// device`.
    async fn quarantine_rig(leases: &Leases) {
        let item = Holder::Item(ItemId::new("demo#1"));
        granted_at_once(leases, &item, &["rig"]).await;
        let watched = leases.release_watched(&item, "test", 1_000).await;
        assert_eq!(watched.len(), 1, "{watched:?}");
        assert_eq!(watched[0].0.instance, "rig");
        assert_eq!(watched[0].1, bosun_config::QUARANTINE_GRACE);
        let watch = Watch {
            item: ItemId::new("demo#1"),
            identity: "test".to_owned(),
            since_ms: 1_000,
        };
        assert!(leases.quarantine("rig", &watch, 70_000, "exit 1: no device", "exit 1"));
    }

    /// A quarantined instance (#206) stays so across a restart: the next manager's gate says so,
    /// and an item's request for it waits until `clear_quarantine`, which grants it. Cleared, it
    /// is free after a third start. `mutant_leases_quarantine_not_blocked` grants the request
    /// at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_quarantine_outlives_a_restart_and_blocks_its_instance() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), RIG);
        let path = journal_at(&dir.path().join("state"));
        {
            let first = Leases::new(&config, &path).unwrap();
            quarantine_rig(&first).await;
        }
        let file = quarantine::quarantine_path(&path);
        assert_eq!(
            file.file_name().unwrap(),
            std::ffi::OsStr::new("bosun.leases.quarantine.json")
        );

        let second = Arc::new(Leases::new(&config, &path).unwrap());
        assert_eq!(second.quarantine_file(), file);
        let gate = second.gate("rig", "test").expect("rig is quarantined");
        assert_eq!(
            gate.kind,
            quarantine::GateKind::Quarantined {
                failure: "exit 1".to_owned()
            }
        );
        assert_eq!(gate.since_ms, 1_000);
        let item = Holder::Item(ItemId::new("demo#2"));
        let wait = tokio::spawn({
            let (leases, item) = (second.clone(), item.clone());
            async move { leases.acquire(request(&item, &["rig"])).await }
        });
        settle().await;
        assert!(second.is_waiting(&item), "a quarantined rig was granted");
        assert_eq!(second.holds(&item), NONE);

        assert!(second.clear_quarantine("rig"));
        assert!(!second.clear_quarantine("rig"));
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("the request is granted once the quarantine is cleared")
            .unwrap()
            .unwrap();
        assert_eq!(second.holds(&item), ["rig"]);
        second.release(&item).await;
        drop(second);

        let third = Leases::new(&config, &path).unwrap();
        assert_eq!(third.gate("rig", "test"), None);
    }

    /// A quarantine file that does not parse (#206) is moved to `<file>.corrupt` and fails
    /// closed: every probed instance (the machine's `rig`, the identity's `dev/test`) is
    /// quarantined as `unreadable`; an unprobed one is not. The file is written anew.
    /// `mutant_leases_corrupt_quarantine_dropped` quarantines nothing.
    #[tokio::test]
    async fn a_quarantine_file_that_does_not_parse_quarantines_every_probed_instance() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(
            dir.path(),
            &format!(
                "{RIG}\n[resource.dev]\nkind = 'device'\nscope = 'identity'\nprobe = 'true'\n\n\
                 [resource.plain]\nkind = 'device'\n"
            ),
        );
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let path = journal_at(&state);
        let file = quarantine::quarantine_path(&path);
        let bad = br#"{"version": 1, "quarantines": [ {"inst"#;
        std::fs::write(&file, bad).unwrap();

        let leases = Leases::new(&config, &path).unwrap();
        for instance in ["rig", "dev/test"] {
            let gate = leases
                .gate(instance, "test")
                .unwrap_or_else(|| panic!("{instance} is not quarantined"));
            assert_eq!(gate.detail, "quarantined: unreadable", "{instance}");
        }
        assert_eq!(leases.gate("plain", "test"), None);
        assert_eq!(std::fs::read(corrupt_path(&file)).unwrap(), bad);
        let written: quarantine::File =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written.version, 1);
        let listed: Vec<(&str, &str)> = written
            .quarantines
            .iter()
            .map(|q| (q.instance.as_str(), q.failure.as_str()))
            .collect();
        assert_eq!(listed, [("dev/test", "unreadable"), ("rig", "unreadable")]);
        assert_eq!(
            written.quarantines[0].detail,
            "the quarantine file could not be read"
        );
        // Another version is as unreadable.
        drop(leases);
        std::fs::write(&file, br#"{"version": 2, "quarantines": []}"#).unwrap();
        let leases = Leases::new(&config, &path).unwrap();
        assert!(leases.gate("rig", "test").is_some());
    }

    /// A quarantine file that cannot be read and cannot be moved aside (#206) is held: it fails
    /// closed in memory and is never written over, since its bytes exist nowhere else. The read
    /// error and the refused rename are the same on every platform: the file's path is a
    /// directory (reading it fails, not with `NotFound`), and `<file>.corrupt` a non-empty
    /// directory (a rename onto it fails). An operator's clear changes memory only; once
    /// `<file>.corrupt` is free the next save moves the original there and writes the file.
    /// A file that can be moved aside at load is written at once.
    /// `mutant_leases_unreadable_quarantine_overwritten` writes over the held file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_quarantine_file_that_cannot_be_read_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), RIG);
        let record = b"synthetic quarantine bytes";
        let unreadable_at = |state: &Path| {
            std::fs::create_dir_all(state).unwrap();
            let path = journal_at(state);
            let file = quarantine::quarantine_path(&path);
            std::fs::create_dir_all(&file).unwrap();
            std::fs::write(file.join("record"), record).unwrap();
            (path, file)
        };
        let listed = |file: &Path| {
            let written: quarantine::File =
                serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
            assert_eq!(written.version, 1);
            written
                .quarantines
                .iter()
                .map(|q| q.instance.clone())
                .collect::<Vec<_>>()
        };

        let (path, file) = unreadable_at(&dir.path().join("state"));
        let aside = corrupt_path(&file);
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::write(aside.join("other"), b"in the way").unwrap();

        let leases = Leases::new(&config, &path).unwrap();
        let gate = leases.gate("rig", "test").expect("rig is quarantined");
        assert_eq!(gate.detail, "quarantined: unreadable");
        assert!(file.is_dir(), "the held file was written over");
        assert!(leases.clear_quarantine("rig"));
        assert_eq!(leases.gate("rig", "test"), None);
        assert!(file.is_dir(), "the held file was written over");
        assert_eq!(std::fs::read(file.join("record")).unwrap(), record);

        std::fs::remove_dir_all(&aside).unwrap();
        quarantine_rig(&leases).await;
        assert_eq!(std::fs::read(aside.join("record")).unwrap(), record);
        assert!(file.is_file());
        assert_eq!(listed(&file), ["rig"]);
        drop(leases);

        let (path, file) = unreadable_at(&dir.path().join("fresh"));
        let leases = Leases::new(&config, &path).unwrap();
        assert!(leases.gate("rig", "test").is_some());
        assert_eq!(
            std::fs::read(corrupt_path(&file).join("record")).unwrap(),
            record
        );
        assert!(file.is_file());
        assert_eq!(listed(&file), ["rig"]);
    }

    /// An older daemon reads only the journal's leases and rewrites it without the keys it does
    /// not know: the quarantine (#206), kept in a file of its own, survives that rewrite.
    /// `mutant_leases_quarantine_in_lease_journal` keeps it in the journal, where it is lost.
    #[tokio::test]
    async fn an_older_daemons_lease_journal_keeps_the_quarantines() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), RIG);
        let path = journal_at(&dir.path().join("state"));
        {
            let first = Leases::new(&config, &path).unwrap();
            quarantine_rig(&first).await;
        }
        std::fs::write(&path, br#"{"leases": []}"#).unwrap();

        let leases = Leases::new(&config, &path).unwrap();
        let gate = leases
            .gate("rig", "test")
            .expect("rig is still quarantined");
        assert_eq!(gate.detail, "quarantined: exit 1: no device");
    }

    /// A quarantine (#206) binds every identity of the daemon, but only the identity that set
    /// it is shown its probe's detail; another sees the word class, and is told once, while the
    /// owner, told by the watch, is never told here. A watched instance reads the same to all.
    /// `mutant_leases_quarantine_detail_across_identities` shows everyone the detail.
    #[tokio::test]
    async fn another_identity_sees_a_quarantine_as_its_word_class_only() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), RIG);
        let leases = Leases::new(&config, &journal_at(&dir.path().join("state"))).unwrap();

        let item = Holder::Item(ItemId::new("demo#1"));
        granted_at_once(&leases, &item, &["rig"]).await;
        assert_eq!(leases.release_watched(&item, "test", 1_000).await.len(), 1);
        for identity in ["test", "other"] {
            let gate = leases.gate("rig", identity).unwrap();
            assert_eq!(gate.kind, quarantine::GateKind::Watched);
            assert_eq!(gate.detail, quarantine::WATCHED_DETAIL);
            assert!(!leases.quarantine_tell("rig", identity));
        }
        let watch = Watch {
            item: ItemId::new("demo#1"),
            identity: "test".to_owned(),
            since_ms: 1_000,
        };
        assert!(leases.quarantine("rig", &watch, 70_000, "exit 1: no device", "exit 1"));

        assert_eq!(
            leases.gate("rig", "other").unwrap().detail,
            "quarantined: exit 1"
        );
        assert_eq!(
            leases.gate("rig", "test").unwrap().detail,
            "quarantined: exit 1: no device"
        );
        assert!(leases.quarantine_tell("rig", "other"));
        assert!(!leases.quarantine_tell("rig", "other"));
        assert!(!leases.quarantine_tell("rig", "test"));
    }

    /// #11 B: a device that becomes hot while held is kept by its holder, and no one else is
    /// granted it: a request for it waits and its gate is `Hot`; a watch that ends meanwhile
    /// leaves it blocked; once it cools (`set_hot(None)`) the waiting request is granted.
    /// `mutant_leases_hot_still_grants` grants it when the watch ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hot_device_is_granted_to_no_one_until_it_cools() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), RIG);
        let leases =
            Arc::new(Leases::new(&config, &journal_at(&dir.path().join("state"))).unwrap());
        let (first, second) = (
            Holder::Item(ItemId::new("demo#1")),
            Holder::Item(ItemId::new("demo#2")),
        );
        granted_at_once(&leases, &first, &["rig"]).await;

        let hot = Hot {
            detail: "hot: battery 42.1 C at or above 42.0 C".to_owned(),
            since_ms: 2_000,
        };
        assert!(leases.set_hot("rig", Some(hot.clone())));
        assert!(!leases.set_hot("rig", Some(hot.clone())));
        assert_eq!(
            leases.holds(&first),
            ["rig"],
            "the holder keeps a hot device"
        );
        let gate = leases.gate("rig", "test").expect("rig is hot");
        assert_eq!(gate.kind, quarantine::GateKind::Hot);
        assert_eq!(
            (gate.since_ms, gate.detail.as_str()),
            (2_000, hot.detail.as_str())
        );
        let seen = leases.seen_by("test", &[]);
        assert_eq!(seen.resources[0].hot.as_deref(), Some(hot.detail.as_str()));

        assert_eq!(leases.release_watched(&first, "test", 1_000).await.len(), 1);
        let wait = tokio::spawn({
            let (leases, second) = (leases.clone(), second.clone());
            async move { leases.acquire(request(&second, &["rig"])).await }
        });
        settle().await;
        assert!(leases.is_waiting(&second), "a hot rig was granted");

        let watch = Watch {
            item: ItemId::new("demo#1"),
            identity: "test".to_owned(),
            since_ms: 1_000,
        };
        assert!(leases.unwatch("rig", &watch));
        settle().await;
        assert!(
            leases.is_waiting(&second),
            "a hot rig was granted when its watch ended"
        );
        assert_eq!(leases.holds(&second), NONE);
        assert_eq!(
            leases.gate("rig", "test").map(|g| g.kind),
            Some(quarantine::GateKind::Hot)
        );

        assert!(leases.set_hot("rig", None));
        assert!(!leases.set_hot("rig", None));
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("the request is granted once the rig cools")
            .unwrap()
            .unwrap();
        assert_eq!(leases.holds(&second), ["rig"]);
        assert_eq!(leases.gate("rig", "test"), None);
        assert_eq!(leases.seen_by("test", &[]).resources[0].hot, None);
    }

    #[tokio::test]
    async fn a_lease_whose_owners_are_gone_is_released_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(
            dir.path(),
            "[resource.a]\nkind = 'device'\n\n[resource.b]\nkind = 'device'\n\n\
             [resource.c]\nkind = 'device'\n",
        );
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let pid = std::process::id();
        let start = bosun_proc::start_time(pid).unwrap().unwrap().raw();
        let me = StoredKey { pid, start };
        // This pid with another start time: a process that is gone.
        let gone = StoredKey {
            pid,
            start: start.wrapping_add(1),
        };
        let journal = Journal {
            leases: vec![
                Stored {
                    holder: StoredHolder::Item("demo#1".to_owned()),
                    resources: vec!["a".to_owned()],
                    daemon: gone,
                    shim: None,
                    granted_ms: 1,
                    identity: None,
                },
                Stored {
                    holder: StoredHolder::Item("demo#2".to_owned()),
                    resources: vec!["b".to_owned()],
                    daemon: gone,
                    shim: Some(me),
                    granted_ms: 2,
                    identity: None,
                },
                Stored {
                    holder: StoredHolder::Command(gone),
                    resources: vec!["c".to_owned()],
                    daemon: gone,
                    shim: None,
                    granted_ms: 3,
                    identity: None,
                },
            ],
        };
        write_journal(&journal_at(&state), &journal).unwrap();

        let leases = Leases::new(&config, &journal_at(&state)).unwrap();
        assert_eq!(leases.holds(&Holder::Item(ItemId::new("demo#1"))), NONE);
        assert_eq!(leases.holds(&Holder::Item(ItemId::new("demo#2"))), ["b"]);
        assert_eq!(leases.holds(&Holder::Command(gone.into())), NONE);
        assert_eq!(journalled(leases.journal()), [entry("item demo#2", &["b"])]);
        // What was released is free: another holder gets it at once.
        let other = Holder::Item(ItemId::new("demo#3"));
        tokio::time::timeout(
            Duration::from_secs(5),
            leases.acquire(request(&other, &["a", "c"])),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
