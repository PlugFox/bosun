//! Control (#7, #67): pauses, the kill switch, the daily cap's hold, the window limit's hold, the
//! reserve's hold, the fast-death breaker's trips and the operator token.
//!
//! Manual pauses are committed to the identity's store and restored before its loops start.
//! A repository pause and an identity-wide pause are independent. Resuming one scope only
//! lifts the manual pause of that scope. Breaker trips and interactive auto-pauses are kept
//! in memory.
//!
//! [`Control`] is daemon-wide and shared by the API and every repository's loop. The API
//! changes it (`control.*`, under the operator token); each loop reads its hold at every step
//! ([`Control::hold`] into the machine's context and the scheduler's gates) and is woken by
//! every change ([`Control::subscribe`]), so a kill switch reaches the running child at once.
//! The loops write back what they observe: the automatic pause of a repository with an
//! interactive session in its checkout, the daily cap of an identity, and the window limit of an
//! account (identity and provider): the loops set it from a session's exit and restore it at
//! start from the stored windows (#10), so it is the one hold here a restart does not lift; and
//! the reserve of an account ([`Reserve`], #10), the figure a loop writes at every usage read,
//! which holds the account's repositories while runs have spent their share of its window.
//!
//! # Holds per provider
//!
//! An account is an identity and a provider. Its limit and reserve hold that provider's
//! candidates ([`Control::hold_of`]). Each loop records the union of its Ready cards'
//! candidate providers ([`Control::set_providers`]). The repository is held as a whole only
//! while all of those accounts are held, as shown by `status` and the overview. The loop skips
//! a card when all its candidates are held. A claim takes the first free candidate in preset
//! order, and the item in flight is held by that provider's account.
//!
//! # The kill switch and board writes
//!
//! The kill switch kills every child, parks every item and stops every board write until it is
//! released. [`Control::board_writes_stopped`] is the flag every board writer checks before a
//! write: the claim procedure here, and the outbox drainer (#65), which must not send a row
//! while it is set.
//!
//! # The operator token
//!
//! An agent session runs as the same OS user and can open its own connection to the endpoint,
//! so the switches take a credential it does not have: a token from the OS's random source,
//! written at every start to the file `bosun_client::operator::path` names (outside every
//! working tree; the daemon refuses to start when it is inside one), and held here as its
//! SHA-256 digest only; a clean stop removes the file if it still holds this daemon's token
//! ([`Control::withdraw`]). The agent's environment never names the file (it is denied by name in
//! `bosun-identity`), and the agent CLI is told not to read or edit it ([`Control::deny_rules`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{ControlStatus, EventBody, KillResult, Method, RepoControl, method};
#[cfg(feature = "web")]
use bosun_api::{RepoPauseParams, RepoPauseState};
use bosun_core::{Gates, Hold};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, RwLock, watch};

use crate::api::call;
use crate::executor::DEFAULT_PROVIDER;
use crate::slots::{Seat, Slots, SlotsView};
use crate::state::{Served, State};

/// The reset until which the window limit of `identity`'s account of `provider` holds the
/// cards of that provider (#10, #299). Never looked up by provider alone.
fn limit_of(
    limits: &BTreeMap<(String, String), i64>,
    identity: &str,
    provider: &str,
) -> Option<i64> {
    if bosun_mutant::mutant!("mutant_control_limit_by_provider") {
        // Mutant (`mutant_control_limit_by_provider`): the latest limit of the provider of any
        // identity.
        return limits
            .iter()
            .filter(|((_, p), _)| p == provider)
            .map(|(_, &until)| until)
            .max();
    }
    limits
        .get(&(identity.to_owned(), provider.to_owned()))
        .copied()
}

/// Whether the reserve of `identity`'s account of `provider` holds the cards of that provider:
/// the entry of (`identity`, `provider`), as [`limit_of`]; never looked up by provider alone.
fn reserve_held(
    reserves: &BTreeMap<(String, String), Reserve>,
    identity: &str,
    provider: &str,
) -> bool {
    if bosun_mutant::mutant!("mutant_control_reserve_of_any_identity") {
        // Mutant (`mutant_control_reserve_of_any_identity`): any identity's held reserve of the
        // provider holds.
        return reserves
            .iter()
            .any(|((_, p), reserve)| p == provider && reserve.held);
    }
    reserves
        .get(&(identity.to_owned(), provider.to_owned()))
        .is_some_and(|reserve| reserve.held)
}

/// The account gates of a repository whose Ready cards run under `providers` (#10, #299): the
/// limit and the reserve of the one provider, as they are; of several, they hold the
/// repository only while every provider's account is held (a limit when each is held by its
/// limit, until the earliest reset; else the reserve). While one of them is free, the
/// repository is not held, and its loop skips cards with no free candidate.
fn account_gates(
    flags: &Flags,
    identity: &str,
    providers: &BTreeSet<String>,
    now_ms: i64,
) -> (Option<i64>, bool) {
    if providers.len() <= 1 {
        let provider = providers.first().map_or(DEFAULT_PROVIDER, String::as_str);
        return (
            limit_of(&flags.limits, identity, provider),
            reserve_held(&flags.reserves, identity, provider),
        );
    }
    let mut until: Option<i64> = None;
    let mut by_limit = true;
    for provider in providers {
        let limit = limit_of(&flags.limits, identity, provider);
        let reserve = reserve_held(&flags.reserves, identity, provider);
        match limit.filter(|&t| now_ms < t) {
            Some(t) => until = Some(until.map_or(t, |u| u.min(t))),
            None if reserve => by_limit = false,
            None => return (None, false),
        }
    }
    if by_limit {
        (until, false)
    } else {
        (None, true)
    }
}

/// The hold names of the API.
pub(crate) fn hold_name(hold: Hold) -> &'static str {
    match hold {
        Hold::Kill => "kill",
        Hold::Pause => "pause",
        Hold::DailyCap => "daily_cap",
        Hold::Limit => "limit",
        Hold::Reserve => "reserve",
    }
}

/// The reserve of an account (identity and provider, #10): the figure the loop writes at every
/// usage read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reserve {
    /// The share of the window, in percent, that runs may not consume, as configured.
    pub(crate) share_pct: u8,
    /// The kind of the window the figure is of; `None` while no window is known.
    pub(crate) kind: Option<String>,
    /// The learned size of the window, in eqv; `None`: unknown.
    pub(crate) size_eqv: Option<u64>,
    /// The eqv of every session of the account (run and interactive) in the current window.
    pub(crate) used_eqv: u64,
    /// What runs may reach: the size less the share.
    pub(crate) limit_eqv: u64,
    /// The figure for a window whose used share the provider reported.
    pub(crate) reported: Option<Reported>,
    /// The reserve holds the account's repositories.
    pub(crate) held: bool,
}

/// One reported window's reserve check, with shares in basis points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reported {
    pub(crate) window_minutes: u32,
    pub(crate) used_bp: u32,
    pub(crate) limit_bp: u32,
    pub(crate) reset_ms: Option<i64>,
    pub(crate) observed_ms: i64,
    pub(crate) held: bool,
}

#[derive(Debug, Default)]
struct ManualPauses {
    all: bool,
    repos: BTreeSet<String>,
}

impl ManualPauses {
    fn set(&mut self, repo: Option<&str>, paused: bool) {
        match repo {
            Some(repo) if paused => {
                self.repos.insert(repo.to_owned());
            }
            Some(repo) => {
                self.repos.remove(repo);
            }
            None => self.all = paused,
        }
    }
}

fn pause_identity(identity: &str) -> &str {
    // Mutant (`mutant_next_pause_shares_identity`): all identities use the same manual pauses.
    if bosun_mutant::mutant!("mutant_next_pause_shares_identity") {
        ""
    } else {
        identity
    }
}

#[derive(Debug, Default)]
struct Flags {
    killed: bool,
    manual: BTreeMap<String, ManualPauses>,
    /// Only used by `mutant_next_pause_restores_after_claim`.
    deferred_pauses: BTreeMap<String, ManualPauses>,
    /// Repositories paused automatically, until when.
    auto: BTreeMap<String, i64>,
    /// When each repository was last resumed by hand: interactive activity before it no longer
    /// pauses it.
    resumed: BTreeMap<String, i64>,
    /// Identities whose daily cap holds their queue, until when.
    daily: BTreeMap<String, i64>,
    /// Accounts (identity, provider) whose provider's window limit holds every card of the
    /// identity that runs under the provider, until the window's reset.
    limits: BTreeMap<(String, String), i64>,
    /// Accounts (identity, provider) with a reserve, to its figure (#10).
    reserves: BTreeMap<(String, String), Reserve>,
    /// Repositories paused by the fast-death breaker, until `bosun resume`.
    tripped: BTreeMap<String, Trip>,
    /// The providers of each repository's Ready cards, as its loop last planned them (#299):
    /// whose accounts hold the repository ([`account_gates`]). A repository with no entry, or
    /// an empty one, is gated by [`DEFAULT_PROVIDER`]'s account.
    providers: BTreeMap<String, BTreeSet<String>>,
}

/// A repository paused by the fast-death breaker (#7).
#[derive(Debug, Clone)]
struct Trip {
    /// The identity the repository belongs to: resuming the identity lifts it.
    identity: String,
    /// Why, for `status`.
    reason: String,
    /// When it tripped, ms since the Unix epoch.
    #[allow(dead_code)] // kept for the record; nothing reads it yet
    at_ms: i64,
}

#[derive(Debug)]
struct Inner {
    flags: Mutex<Flags>,
    /// Admission for new claims shares a read lock. Manual changes take the write lock
    /// through the DB commit and the in-memory update.
    admission: Mutex<BTreeMap<String, Arc<RwLock<()>>>>,
    /// Serializes a repository's new claim with a board import.
    claim_locks: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    /// The identities' session slots (#9, #10, [`crate::slots`]). Not in [`Flags`], and a
    /// change does not bump: a slot moving must not wake every loop's `on_control`.
    slots: Mutex<Slots>,
    /// The board writes are stopped (the kill switch).
    stopped: AtomicBool,
    /// Bumped at every change.
    changed: watch::Sender<u64>,
    /// The digest of the operator token.
    operator: [u8; 32],
    /// The token's file, for the agent CLI's deny rules.
    operator_file: Option<PathBuf>,
}

/// The control state; cloning shares it.
#[derive(Debug, Clone)]
pub(crate) struct Control {
    inner: Arc<Inner>,
}

impl Default for Control {
    /// Control with a token nobody was given: the switches refuse every caller.
    fn default() -> Self {
        Self::with_token(&fresh_token(), None)
    }
}

/// A new operator token: the prefix and 32 bytes of the OS's random source in hex.
pub(crate) fn fresh_token() -> String {
    random_token(bosun_client::operator::PREFIX).expect("the OS's random source is available")
}

/// A distinct credential of the given kind, from 32 bytes of OS randomness.
pub(crate) fn random_token(prefix: &str) -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    let mut token = prefix.to_owned();
    for b in bytes {
        let _ = write!(token, "{b:02x}");
    }
    Ok(token)
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl Control {
    /// Control that admits `token`; `file` is where the token was written.
    pub(crate) fn with_token(token: &str, file: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Inner {
                flags: Mutex::new(Flags::default()),
                admission: Mutex::default(),
                claim_locks: Mutex::default(),
                slots: Mutex::new(Slots::default()),
                stopped: AtomicBool::new(false),
                changed: watch::Sender::new(0),
                operator: digest(token),
                operator_file: file,
            }),
        }
    }

    fn flags(&self) -> MutexGuard<'_, Flags> {
        self.inner
            .flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn slots(&self) -> MutexGuard<'_, Slots> {
        self.inner
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits for a repository's claim or import to finish before starting another.
    pub(crate) async fn lock_claims(&self, repo: &str) -> OwnedMutexGuard<()> {
        let lock = self
            .inner
            .claim_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(repo.to_owned())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    pub(crate) fn admission(&self, identity: &str) -> Arc<RwLock<()>> {
        self.inner
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(identity.to_owned())
            .or_default()
            .clone()
    }

    /// Restores the identity's manual pauses before any of its repositories run.
    pub(crate) async fn restore_pauses(&self, served: &Served) -> Result<(), bosun_store::Error> {
        let scopes = served.store.reader().operator_pauses().await?;
        let mut flags = self.flags();
        // Mutant (`mutant_next_pause_restores_after_claim`): restore after the first claim.
        let pauses = if bosun_mutant::mutant!("mutant_next_pause_restores_after_claim") {
            &mut flags.deferred_pauses
        } else {
            &mut flags.manual
        };
        let manual = pauses
            .entry(pause_identity(&served.name).to_owned())
            .or_default();
        for scope in scopes {
            manual.set(scope.as_deref(), true);
        }
        Ok(())
    }

    pub(crate) fn after_claim(&self, identity: &str) {
        if bosun_mutant::mutant!("mutant_next_pause_restores_after_claim") {
            let mut flags = self.flags();
            if let Some(pauses) = flags.deferred_pauses.remove(identity) {
                flags.manual.insert(identity.to_owned(), pauses);
            }
        }
    }

    /// The operator's pause, which lasts until a resume of its scope.
    pub(crate) fn manually_paused(&self, identity: &str, repo: &str) -> bool {
        self.flags()
            .manual
            .get(pause_identity(identity))
            .is_some_and(|pauses| pauses.all || pauses.repos.contains(repo))
    }

    /// Seats repository `repo`'s loop in `identity`'s session slots, unknown until its first
    /// poll ends; a seat of `repo` already there is replaced.
    pub(crate) fn slot_join(&self, identity: &str, repo: &str, priority: u32, limit: u32) -> Seat {
        Seat::join(self, identity, repo, priority, limit)
    }

    /// `identity`'s session slots, for `status`; `None` while no loop of it has a seat.
    pub(crate) fn slots_of(&self, identity: &str) -> Option<SlotsView> {
        self.slots().view(identity)
    }

    fn bump(&self) {
        self.inner.changed.send_modify(|n| *n += 1);
    }

    /// Refuses a request whose operator token is not this daemon's.
    pub(crate) fn authorize(&self, token: &str) -> Result<(), ErrorObject> {
        if bosun_mutant::mutant!("mutant_control_no_operator_token") {
            // Mutant: any caller may throw the switches.
            return Ok(());
        }
        // Digests compared, so the comparison's time says nothing of the token.
        if digest(token) == self.inner.operator {
            Ok(())
        } else {
            Err(ErrorObject::new(
                code::UNAUTHORIZED,
                "the control switches take the operator token (bosun_client::operator)",
            ))
        }
    }

    pub(crate) fn sign_ready_preview(&self, scope: &[u8]) -> String {
        use hmac::{Hmac, KeyInit as _, Mac as _};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.inner.operator)
            .expect("HMAC accepts a 32-byte key");
        mac.update(b"bosun Ready placement preview\0");
        mac.update(scope);
        mac.finalize()
            .into_bytes()
            .iter()
            .fold(String::with_capacity(64), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
    }

    /// Wakes on every change.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    pub(crate) fn revision(&self) -> u64 {
        *self.inner.changed.borrow()
    }

    /// Throws or releases the kill switch.
    pub(crate) fn set_killed(&self, killed: bool) {
        self.flags().killed = killed;
        self.inner.stopped.store(killed, Ordering::SeqCst);
        self.bump();
    }

    pub(crate) fn killed(&self) -> bool {
        self.flags().killed
    }

    /// Every board writer checks this before a write: while the kill switch is thrown nothing
    /// is written to any board. The outbox drainer (#65) must check it before each row.
    pub(crate) fn board_writes_stopped(&self) -> bool {
        if bosun_mutant::mutant!("mutant_control_kill_keeps_writing") {
            // Mutant: the kill switch leaves board writes going.
            return false;
        }
        self.inner.stopped.load(Ordering::SeqCst)
    }

    /// Commits a pause or resume before changing the live gates or waking the loops.
    pub(crate) async fn persist_pause(
        &self,
        writer: &bosun_store::Writer,
        identity: &str,
        repo: Option<&str>,
        paused: bool,
    ) -> Result<(), bosun_store::Error> {
        let admission = self.admission(identity);
        let _guard = admission.write().await;
        writer.set_operator_pause(repo, paused).await?;
        self.apply_pause(identity, repo, paused, Some(now_ms()));
        Ok(())
    }

    // The native resume also resets automatic pauses and breaker trips. A dashboard queue
    // change only edits the manual pause and leaves those independent holds in place.
    fn apply_pause(
        &self,
        identity: &str,
        repo: Option<&str>,
        paused: bool,
        resume_at: Option<i64>,
    ) {
        {
            let mut flags = self.flags();
            flags
                .manual
                .entry(pause_identity(identity).to_owned())
                .or_default()
                .set(repo, paused);
            if !paused && let Some(at_ms) = resume_at {
                if let Some(repo) = repo {
                    flags.auto.remove(repo);
                    flags.tripped.remove(repo);
                    flags.resumed.insert(repo.to_owned(), at_ms);
                } else {
                    flags.tripped.retain(|_, trip| trip.identity != identity);
                }
            }
        }
        self.bump();
    }

    #[cfg(test)]
    pub(crate) fn pause(&self, identity: &str, repo: Option<&str>) {
        self.apply_pause(identity, repo, true, None);
    }

    #[cfg(test)]
    pub(crate) fn resume(&self, identity: &str, repo: Option<&str>, at_ms: i64) {
        self.apply_pause(identity, repo, false, Some(at_ms));
    }

    /// Pauses `repo` of `identity` for the fast-death breaker (#7), with `reason`, until a
    /// resume of the repository or of the identity.
    pub(crate) fn trip(&self, identity: &str, repo: &str, reason: String, at_ms: i64) {
        self.flags().tripped.insert(
            repo.to_owned(),
            Trip {
                identity: identity.to_owned(),
                reason,
                at_ms,
            },
        );
        self.bump();
    }

    /// When `repo` was last resumed by hand.
    pub(crate) fn resumed_at(&self, repo: &str) -> Option<i64> {
        self.flags().resumed.get(repo).copied()
    }

    /// Sets or clears the automatic pause of `repo`; `true` when it changed.
    pub(crate) fn set_auto(&self, repo: &str, until_ms: Option<i64>) -> bool {
        let changed = {
            let mut flags = self.flags();
            let before = flags.auto.get(repo).copied();
            match until_ms {
                Some(until) => flags.auto.insert(repo.to_owned(), until),
                None => flags.auto.remove(repo),
            };
            before.is_some() != until_ms.is_some()
        };
        if changed {
            self.bump();
        }
        changed
    }

    /// Sets or clears the daily cap's hold of `identity`; `true` when it changed.
    pub(crate) fn set_daily(&self, identity: &str, until_ms: Option<i64>) -> bool {
        let changed = {
            let mut flags = self.flags();
            let before = match until_ms {
                Some(until) => flags.daily.insert(identity.to_owned(), until),
                None => flags.daily.remove(identity),
            };
            before != until_ms
        };
        if changed {
            self.bump();
        }
        changed
    }

    /// Holds every repository of `identity` that runs `provider` until `until_ms`, the reset of
    /// the account's window (#10, #2 rule 3: the account is the pair, never the provider alone).
    /// Keeps the later of the stored and the new reset: a five-hour reset does not shorten a
    /// seven-day hold, and a stored reset that has passed is replaced. `true` when it changed.
    pub(crate) fn set_limit(&self, identity: &str, provider: &str, until_ms: i64) -> bool {
        let changed = {
            let mut flags = self.flags();
            let entry = flags
                .limits
                .entry((identity.to_owned(), provider.to_owned()))
                .or_insert(i64::MIN);
            if until_ms > *entry {
                *entry = until_ms;
                true
            } else {
                false
            }
        };
        if changed {
            self.bump();
        }
        changed
    }

    /// Stores the reserve figure of the account (`identity`, `provider`); `None` removes it
    /// (#10). Bumps and returns `true` only when whether it holds changed: a figure that moves
    /// without changing that is stored quietly, since the loop writes it at every usage read.
    pub(crate) fn set_reserve(
        &self,
        identity: &str,
        provider: &str,
        reserve: Option<Reserve>,
    ) -> bool {
        let changed = {
            let mut flags = self.flags();
            let key = (identity.to_owned(), provider.to_owned());
            let held = reserve.as_ref().is_some_and(|r| r.held);
            let before = match reserve {
                Some(reserve) => flags.reserves.insert(key, reserve),
                None => flags.reserves.remove(&key),
            };
            before.is_some_and(|r| r.held) != held
        };
        if changed {
            self.bump();
        }
        changed
    }

    /// The providers of `identity`'s accounts with a stored reserve figure; never another
    /// identity's (#2 rule 3).
    pub(crate) fn reserves_of(&self, identity: &str) -> Vec<String> {
        self.flags()
            .reserves
            .keys()
            .filter(|(who, _)| who == identity)
            .map(|(_, provider)| provider.clone())
            .collect()
    }

    /// The reserve figure of the account (`identity`, `provider`), if one is stored.
    pub(crate) fn reserve_of(&self, identity: &str, provider: &str) -> Option<Reserve> {
        self.flags()
            .reserves
            .get(&(identity.to_owned(), provider.to_owned()))
            .cloned()
    }

    /// The stored reset of the account (`identity`, `provider`) while `now_ms` is before it,
    /// else `None`. Never looked up by provider alone (#2 rule 3).
    pub(crate) fn limit_until(&self, identity: &str, provider: &str, now_ms: i64) -> Option<i64> {
        let flags = self.flags();
        if bosun_mutant::mutant!("mutant_overview_limit_of_any_identity") {
            // Mutant (`mutant_overview_limit_of_any_identity`): the latest reset of the provider
            // of any identity.
            return flags
                .limits
                .iter()
                .filter(|((_, p), _)| p == provider)
                .map(|(_, &until)| until)
                .max()
                .filter(|&until| now_ms < until);
        }
        flags
            .limits
            .get(&(identity.to_owned(), provider.to_owned()))
            .copied()
            .filter(|&until| now_ms < until)
    }

    /// The providers of `identity` whose window limit holds it at `now_ms`, with the reset, by
    /// provider.
    pub(crate) fn limits_of(&self, identity: &str, now_ms: i64) -> Vec<(String, i64)> {
        self.flags()
            .limits
            .iter()
            .filter(|((who, _), until)| who == identity && now_ms < **until)
            .map(|((_, provider), until)| (provider.clone(), *until))
            .collect()
    }

    /// Records the providers of `repo`'s Ready cards, as its loop planned them (#299): the
    /// accounts whose holds hold the repository from here on. Not a change that bumps: the loop
    /// that sets it plans with it at once, and nothing else waits on it.
    pub(crate) fn set_providers(&self, repo: &str, providers: BTreeSet<String>) {
        self.flags().providers.insert(repo.to_owned(), providers);
    }

    /// The scheduler's gates of `repo` of `identity` at `now_ms`, its account gates those of
    /// the providers of its Ready cards ([`Control::set_providers`]).
    pub(crate) fn gates(&self, identity: &str, repo: &str, now_ms: i64) -> Gates {
        let flags = self.flags();
        let providers = flags.providers.get(repo).cloned().unwrap_or_default();
        Self::gates_in(&flags, identity, repo, &providers, now_ms)
    }

    /// The scheduler's gates of `repo` of `identity` at `now_ms` for a card of `provider`
    /// alone: the item in flight's, or one card's before its claim (#299).
    pub(crate) fn gates_of(
        &self,
        identity: &str,
        repo: &str,
        provider: &str,
        now_ms: i64,
    ) -> Gates {
        let providers = BTreeSet::from([provider.to_owned()]);
        Self::gates_in(&self.flags(), identity, repo, &providers, now_ms)
    }

    fn gates_in(
        flags: &Flags,
        identity: &str,
        repo: &str,
        providers: &BTreeSet<String>,
        now_ms: i64,
    ) -> Gates {
        let auto = flags.auto.get(repo).is_some_and(|&until| now_ms < until);
        let manual = flags.manual.get(pause_identity(identity));
        let mut paused_repos = BTreeSet::new();
        if manual.is_some_and(|pauses| pauses.repos.contains(repo))
            || auto
            || flags.tripped.contains_key(repo)
        {
            paused_repos.insert(repo.to_owned());
        }
        let (limit_until_ms, reserve) = account_gates(flags, identity, providers, now_ms);
        Gates {
            killed: flags.killed,
            paused: manual.is_some_and(|pauses| pauses.all),
            paused_repos,
            daily_cap_until_ms: flags.daily.get(identity).copied(),
            limit_until_ms,
            reserve,
            busy_repos: BTreeSet::new(),
        }
    }

    /// The hold in force on `repo` of `identity` at `now_ms`.
    pub(crate) fn hold(&self, identity: &str, repo: &str, now_ms: i64) -> Option<Hold> {
        self.gates(identity, repo, now_ms).hold(repo, now_ms)
    }

    /// The hold in force on a card of `provider` in `repo` of `identity` at `now_ms`.
    pub(crate) fn hold_of(
        &self,
        identity: &str,
        repo: &str,
        provider: &str,
        now_ms: i64,
    ) -> Option<Hold> {
        self.gates_of(identity, repo, provider, now_ms)
            .hold(repo, now_ms)
    }

    /// The control state of `identity` and its repositories (by name).
    pub(crate) fn status(&self, identity: &str, repos: &[String], now_ms: i64) -> ControlStatus {
        let flags = self.flags();
        let manual = flags.manual.get(pause_identity(identity));
        let rows = repos
            .iter()
            .map(|repo| {
                let providers = flags.providers.get(repo).cloned().unwrap_or_default();
                let hold =
                    Self::gates_in(&flags, identity, repo, &providers, now_ms).hold(repo, now_ms);
                RepoControl {
                    repo: repo.clone(),
                    paused: manual.is_some_and(|pauses| pauses.repos.contains(repo)),
                    auto_paused_until_ms: flags.auto.get(repo).copied().filter(|&t| now_ms < t),
                    hold: hold.map(|h| hold_name(h).to_owned()),
                    tripped: flags.tripped.get(repo).map(|trip| trip.reason.clone()),
                }
            })
            .collect();
        ControlStatus {
            identity: identity.to_owned(),
            killed: flags.killed,
            paused: manual.is_some_and(|pauses| pauses.all),
            daily_cap_until_ms: flags.daily.get(identity).copied().filter(|&t| now_ms < t),
            repos: rows,
        }
    }

    /// The agent CLI's deny rules for the operator token's file: read and edit refused. A rule
    /// list is not a boundary (see the module documentation), but it keeps the file out of a
    /// session that is only wandering.
    pub(crate) fn deny_rules(&self) -> Vec<String> {
        let Some(file) = &self.inner.operator_file else {
            return Vec::new();
        };
        let rule_path = rule_path(file);
        ["Read", "Edit", "Write"]
            .iter()
            .map(|tool| format!("{tool}({rule_path})"))
            .collect()
    }

    /// Removes the operator token's file at a clean stop, when it still holds this daemon's
    /// token: a token another daemon has since written there is left alone. Best effort.
    pub(crate) fn withdraw(&self) {
        if bosun_mutant::mutant!("mutant_control_keep_operator_token") {
            // Mutant: the token is left behind.
            return;
        }
        let Some(file) = &self.inner.operator_file else {
            return;
        };
        let ours = std::fs::read_to_string(file)
            .is_ok_and(|text| digest(text.trim()) == self.inner.operator);
        if ours && let Err(e) = std::fs::remove_file(file) {
            crate::log::log!(
                "bosund: cannot remove the operator token {}: {e}",
                file.display()
            );
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The status of `served`'s identity.
fn status_of(state: &State, served: &Served) -> ControlStatus {
    state
        .control
        .status(&served.name, &served.repo_names(), now_ms())
}

/// The repository `repo` of `served`, by name; refused when the identity has none of that name.
fn check_repo(served: &Served, repo: Option<&str>) -> Result<(), ErrorObject> {
    match repo {
        Some(name) if !served.repos.snapshot().list.iter().any(|(n, _)| n == name) => {
            Err(ErrorObject::new(
                code::INVALID_PARAMS,
                format!("identity {} has no repository named {name:?}", served.name),
            ))
        }
        _ => Ok(()),
    }
}

#[cfg(feature = "web")]
pub(crate) fn repo_pause_state(status: ControlStatus) -> RepoPauseState {
    let repo = status
        .repos
        .into_iter()
        .next()
        .expect("one selected repository");
    let hold = match repo.hold.as_deref() {
        Some("pause") if !repo.paused && !status.paused && repo.tripped.is_some() => {
            Some("breaker".to_owned())
        }
        Some("pause") if !repo.paused && !status.paused && repo.auto_paused_until_ms.is_some() => {
            Some("interactive_pause".to_owned())
        }
        _ => repo.hold,
    };
    RepoPauseState {
        identity: status.identity,
        repo: repo.repo,
        paused: repo.paused,
        identity_paused: status.paused,
        hold,
    }
}

#[cfg(feature = "web")]
pub(crate) async fn set_repo_pause(
    state: &State,
    params: RepoPauseParams,
    paused: bool,
) -> Result<RepoPauseState, ErrorObject> {
    let served = state.identity(&params.identity)?;
    check_repo(served, Some(&params.repo))?;
    let control = state.control.clone();
    let writer = served.store.writer().clone();
    let events = served.events.clone();
    let identity = served.name.clone();
    let repo = params.repo;
    // Keep the durable and live gates in sync even if the HTTP connection goes away.
    tokio::spawn(async move {
        let admission = control.admission(&identity);
        let _guard = admission.write().await;
        let status = || control.status(&identity, std::slice::from_ref(&repo), now_ms());
        if status().repos[0].paused == paused {
            return Err(ErrorObject::new(code::CONFLICT, "Repository pause changed"));
        }
        writer
            .set_operator_pause(Some(&repo), paused)
            .await
            .map_err(crate::api::failed)?;
        control.apply_pause(&identity, Some(&repo), paused, None);
        let confirmed = repo_pause_state(status());
        events.publish(EventBody::ControlChanged {
            state: if paused { "paused" } else { "running" }.to_owned(),
            repo: Some(repo),
        });
        Ok(confirmed)
    })
    .await
    .map_err(crate::api::failed)?
}

/// The `control.*` methods. The switches check the operator token before anything else, so a
/// caller without it learns nothing of the identities either.
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    let control = &state.control;
    match name {
        method::ControlStatus::NAME => {
            call::<method::ControlStatus, _, _>(p, |p| async move {
                Ok(status_of(state, state.identity(&p.identity)?))
            })
            .await
        }
        method::ControlPause::NAME | method::ControlResume::NAME => {
            let pause = name == method::ControlPause::NAME;
            call::<method::ControlPause, _, _>(p, |p| async move {
                control.authorize(&p.operator)?;
                let served = state.identity(&p.identity)?;
                check_repo(served, p.repo.as_deref())?;
                let control = control.clone();
                let writer = served.store.writer().clone();
                let events = served.events.clone();
                let identity = served.name.clone();
                // Finish applying a committed change even if its requesting connection ends.
                tokio::spawn(async move {
                    control
                        .persist_pause(&writer, &identity, p.repo.as_deref(), pause)
                        .await?;
                    events.publish(EventBody::ControlChanged {
                        state: if pause { "paused" } else { "running" }.to_owned(),
                        repo: p.repo,
                    });
                    Ok::<_, bosun_store::Error>(())
                })
                .await
                .map_err(|e| {
                    ErrorObject::new(code::INTERNAL_ERROR, format!("operator pause: {e}"))
                })?
                .map_err(|e| {
                    ErrorObject::new(code::INTERNAL_ERROR, format!("operator pause: {e}"))
                })?;
                Ok(status_of(state, served))
            })
            .await
        }
        method::ControlKill::NAME => {
            call::<method::ControlKill, _, _>(p, |p| async move {
                control.authorize(&p.operator)?;
                control.set_killed(!p.release);
                let state_name = if p.release { "running" } else { "killed" };
                crate::log::log!(
                    "bosund: the kill switch is {}",
                    if p.release { "released" } else { "thrown" }
                );
                for served in state.identities.values() {
                    served.events.publish(EventBody::ControlChanged {
                        state: state_name.to_owned(),
                        repo: None,
                    });
                }
                Ok(KillResult {
                    killed: control.killed(),
                })
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

/// An absolute path in the agent CLI's rule syntax: `//` and the path with forward slashes, a
/// Windows drive as its lowercase letter (`//c/Users/...`).
fn rule_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        format!(
            "//{}{}",
            char::from(bytes[0].to_ascii_lowercase()),
            &text[2..]
        )
    } else {
        format!("/{text}")
    }
}

/// Refuses the operator token's `file` when it is inside one of `checkouts`: an agent works
/// there and could read it.
pub(crate) fn outside_checkouts(file: &Path, checkouts: &[&Path]) -> Result<(), String> {
    match checkouts.iter().find(|c| file.starts_with(c)) {
        Some(inside) => Err(format!(
            "the operator token's file {} is inside the checkout {}: an agent works there; set {} \
             to a file outside every repository",
            file.display(),
            inside.display(),
            bosun_client::operator::FILE_ENV
        )),
        None => Ok(()),
    }
}

/// Writes a fresh operator token to `file` (user-only: mode 0600 on Unix, the profile's ACL on
/// Windows) and returns it. Refuses a file inside a repository's checkout.
pub(crate) fn issue(file: &Path, checkouts: &[&Path]) -> Result<String, String> {
    outside_checkouts(file, checkouts)?;
    let token = fresh_token();
    let shown = |e: std::io::Error| format!("the operator token's file {}: {e}", file.display());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(shown)?;
    }
    let tmp = file.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&tmp).map_err(shown)?;
        std::io::Write::write_all(&mut out, format!("{token}\n").as_bytes()).map_err(shown)?;
    }
    std::fs::rename(&tmp, file).map_err(shown)?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_checked() {
        let token = fresh_token();
        assert!(token.starts_with("bosun-operator-"), "{token}");
        let control = Control::with_token(&token, None);
        assert!(control.authorize(&token).is_ok());
        assert!(control.authorize("bosun-operator-forged").is_err());
        assert!(control.authorize("").is_err());
    }

    #[test]
    fn holds_and_their_order() {
        let control = Control::default();
        assert_eq!(control.hold("me", "a", 0), None);
        control.pause("me", Some("a"));
        assert_eq!(control.hold("me", "a", 0), Some(Hold::Pause));
        assert_eq!(
            control.hold("me", "b", 0),
            None,
            "a repository's pause is its own"
        );
        control.resume("me", Some("a"), 5);
        assert_eq!(control.hold("me", "a", 0), None);
        assert_eq!(control.resumed_at("a"), Some(5));

        control.pause("me", None);
        assert_eq!(control.hold("me", "b", 0), Some(Hold::Pause));
        assert_eq!(
            control.hold("other", "c", 0),
            None,
            "an identity's pause is its own"
        );
        control.resume("me", None, 6);
        assert_eq!(control.hold("me", "b", 0), None);

        assert!(control.set_auto("a", Some(100)));
        assert_eq!(control.hold("me", "a", 99), Some(Hold::Pause));
        assert_eq!(control.hold("me", "a", 100), None, "the idle time ran out");
        assert!(!control.set_auto("a", Some(200)));
        assert!(control.set_auto("a", None));

        assert!(control.set_daily("me", Some(50)));
        assert_eq!(control.hold("me", "a", 49), Some(Hold::DailyCap));
        assert_eq!(control.hold("me", "a", 50), None, "local midnight passed");

        control.set_killed(true);
        assert!(control.board_writes_stopped());
        assert_eq!(control.hold("other", "z", 0), Some(Hold::Kill));
        control.set_killed(false);
        assert!(!control.board_writes_stopped());
    }

    #[tokio::test]
    async fn durable_operator_pause_scopes_and_identities_stay_independent() {
        use crate::view_tests::{TOKEN, World};
        use serde_json::json;

        let mut world =
            World::with_repos("", true, &[("alpha", "a"), ("beta", "b"), ("gamma", "a")]).await;
        let scoped = json!({"identity": "a", "repo": "alpha", "operator": TOKEN});
        let all = json!({"identity": "a", "operator": TOKEN});
        let paused = world.ok("control.pause", scoped.clone()).await;
        assert_eq!(paused["paused"], false);
        assert_eq!(paused["repos"][0]["hold"], "pause");
        assert!(paused["repos"][1]["hold"].is_null());

        world.ok("control.pause", all.clone()).await;
        let other = world.ok("control.status", json!({"identity": "b"})).await;
        assert_eq!(other["paused"], false, "another identity was paused");
        assert!(other["repos"][0]["hold"].is_null());
        let resumed = world.ok("control.resume", scoped.clone()).await;
        assert_eq!(resumed["paused"], true);
        assert_eq!(resumed["repos"][0]["paused"], false);
        assert_eq!(resumed["repos"][0]["hold"], "pause");
        world.ok("control.pause", scoped.clone()).await;

        world.state.control.set_auto("beta", Some(i64::MAX));
        let config = world.config();
        crate::state::shut_down(std::mem::take(&mut world.state.identities)).await;
        world.state.control = Control::with_token(TOKEN, None);
        world.state.identities =
            crate::state::open_with_pauses(&config, "restart", &world.state.control)
                .await
                .unwrap();
        let restored = world.ok("control.status", json!({"identity": "a"})).await;
        assert_eq!(restored["paused"], true);
        assert_eq!(restored["repos"][0]["paused"], true);
        assert_eq!(restored["repos"][1]["hold"], "pause");
        let other = world.ok("control.status", json!({"identity": "b"})).await;
        assert!(
            other["repos"][0]["hold"].is_null(),
            "the automatic pause was transient"
        );

        let resumed = world.ok("control.resume", all).await;
        assert_eq!(resumed["paused"], false);
        assert_eq!(resumed["repos"][0]["hold"], "pause");
        assert!(resumed["repos"][1]["hold"].is_null());
        world.ok("control.resume", scoped).await;
        let next_boot = Control::default();
        next_boot
            .restore_pauses(&world.state.identities["a"])
            .await
            .unwrap();
        assert!(!next_boot.manually_paused("a", "alpha"));
        world.close().await;
    }

    #[tokio::test]
    async fn durable_operator_pause_refuses_failed_writes_without_changing_admission() {
        let dir = tempfile::tempdir().unwrap();
        let store = bosun_store::Store::open(
            dir.path().join("identity.db"),
            bosun_store::Options::default(),
        )
        .await
        .unwrap();
        let writer = store.writer().clone();
        let control = Control::default();
        control
            .persist_pause(&writer, "a", Some("held"), true)
            .await
            .unwrap();
        store.close().await.unwrap();

        assert!(
            control
                .persist_pause(&writer, "a", Some("held"), false)
                .await
                .is_err()
        );
        assert!(control.manually_paused("a", "held"));
        assert!(
            control
                .persist_pause(&writer, "a", None, true)
                .await
                .is_err()
        );
        assert!(!control.manually_paused("a", "free"));
    }

    #[test]
    fn a_window_limit_holds_every_repository_of_its_identity_and_no_other() {
        let control = Control::default();
        assert!(control.set_limit("me", "claude", 100));
        assert_eq!(control.hold("me", "a", 99), Some(Hold::Limit));
        assert_eq!(control.hold("me", "b", 99), Some(Hold::Limit));
        assert_eq!(
            control.hold("other", "a", 99),
            None,
            "another identity's account is not the spent one, even on the same repository name"
        );
        assert_eq!(control.hold("me", "a", 100), None, "the window reset");

        assert!(
            !control.set_limit("me", "claude", 50),
            "an earlier reset does not shorten the stored hold"
        );
        assert_eq!(control.hold("me", "a", 99), Some(Hold::Limit));
        assert!(control.set_limit("me", "claude", 200));
        assert_eq!(control.hold("me", "a", 199), Some(Hold::Limit));

        assert!(control.set_limit("other", "codex", 300));
        assert_eq!(
            control.hold("other", "a", 250),
            None,
            "the repositories of `other` run claude, not codex"
        );
    }

    #[test]
    fn a_spent_reserve_holds_every_repository_of_its_identity_and_no_other() {
        let control = Control::default();
        let held = Reserve {
            share_pct: 20,
            kind: Some("five_hour".to_owned()),
            size_eqv: Some(1000),
            used_eqv: 850,
            limit_eqv: 800,
            reported: None,
            held: true,
        };
        assert!(control.set_reserve("me", "claude", Some(held.clone())));
        assert_eq!(control.hold("me", "a", 0), Some(Hold::Reserve));
        assert_eq!(control.hold("me", "b", 0), Some(Hold::Reserve));
        assert_eq!(
            control.hold("other", "a", 0),
            None,
            "another identity's account is not the spent one, even on the same repository name"
        );

        let moved = Reserve {
            used_eqv: 900,
            ..held.clone()
        };
        assert!(
            !control.set_reserve("me", "claude", Some(moved)),
            "a figure that still holds is stored quietly"
        );
        assert_eq!(
            control.reserve_of("me", "claude").map(|r| r.used_eqv),
            Some(900)
        );
        let free = Reserve {
            used_eqv: 100,
            held: false,
            ..held.clone()
        };
        assert!(control.set_reserve("me", "claude", Some(free)));
        assert_eq!(control.hold("me", "a", 0), None);

        assert!(control.set_reserve("me", "claude", Some(held.clone())));
        assert!(control.set_limit("me", "claude", 100));
        assert_eq!(
            control.hold("me", "a", 99),
            Some(Hold::Limit),
            "the limit ranks before the reserve"
        );

        assert!(control.set_reserve("other", "codex", Some(held)));
        assert_eq!(
            control.hold("other", "a", 0),
            None,
            "the repositories of `other` run claude, not codex"
        );

        assert!(control.set_reserve("me", "claude", None));
        assert_eq!(control.reserve_of("me", "claude"), None);
        assert_eq!(control.hold("me", "a", 100), None);
    }

    #[test]
    fn an_accounts_limit_is_read_back_only_for_its_own_identity() {
        let control = Control::default();
        control.set_limit("me", "claude", 100);
        assert_eq!(control.limit_until("me", "claude", 99), Some(100));
        assert_eq!(
            control.limit_until("me", "claude", 100),
            None,
            "the window reset"
        );
        assert_eq!(
            control.limit_until("other", "claude", 99),
            None,
            "another identity's account is not this one"
        );
        assert_eq!(control.limit_until("me", "codex", 99), None);
        assert_eq!(control.limits_of("me", 99), [("claude".to_owned(), 100)]);
        assert_eq!(control.limits_of("other", 99), []);
    }

    #[test]
    fn deny_rules_name_the_file() {
        assert_eq!(
            rule_path(Path::new(r"C:\Users\u\x.token")),
            "//c/Users/u/x.token"
        );
        assert_eq!(rule_path(Path::new("/home/u/x.token")), "//home/u/x.token");
        let control = Control::with_token("t", Some(PathBuf::from("/run/b.operator")));
        assert_eq!(
            control.deny_rules(),
            [
                "Read(//run/b.operator)",
                "Edit(//run/b.operator)",
                "Write(//run/b.operator)"
            ]
        );
    }

    #[test]
    fn the_token_file_is_written_and_never_in_a_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run").join("bosund.operator");
        let token = issue(&file, &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), token);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A restart writes a new one.
        assert_ne!(issue(&file, &[]).unwrap(), token);
        let checkout = dir.path().join("run");
        assert!(issue(&file, &[&checkout]).is_err());
    }

    #[test]
    fn a_clean_stop_removes_only_its_own_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bosund.operator");
        let token = issue(&file, &[]).unwrap();
        let control = Control::with_token(&token, Some(file.clone()));
        control.withdraw();
        assert!(!file.exists(), "the daemon's own token is left behind");
        // Withdrawing again, with the file gone, does nothing.
        control.withdraw();

        // Another daemon wrote its token there since: it stays.
        let mine = issue(&file, &[]).unwrap();
        let theirs = issue(&file, &[]).unwrap();
        Control::with_token(&mine, Some(file.clone())).withdraw();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), theirs);
    }
}
