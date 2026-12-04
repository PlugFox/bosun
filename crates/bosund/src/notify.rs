//! The `notify.channel.*` methods (#9, the decision on channels): an identity's notification
//! channels, their rows in its own store and their secrets in the OS credential store.
//!
//! Every method works on the identity it names: its store's rows and the credential entries
//! `notify/<identity>/<name>/<id>` (the id random per row; an older row's entry has none),
//! nothing of another identity's. `add`, `remove` and `test` take
//! the operator token.
//!
//! - `add` checks the channel through [`bosun_notify::build`], writes the secret to the
//!   credential store, then the row; if the row cannot be written, the entry is deleted again.
//! - `remove` deletes the entry, then marks the row removed.
//! - `list` reads each entry only to say whether it is there, and drops the value at once.
//! - `test` sends one message now, outside any outbox.
//!
//! `notify.hook` takes one hook call of an interactive session (#208) and queues at most one
//! notice; it sends nothing. In order: the operator token; the identity, and the transcript
//! under its Claude configuration directory (else refused, so a hook copied into another
//! identity's directory never notifies the wrong identity's channels, #2); the working
//! directory inside one of its repositories (else nothing: where two identities share one
//! Claude configuration directory, the other identity's sessions run the same hook); a run's
//! own session (nothing: its hooks normally never run, `--setting-sources project`, and this is
//! the second guard); then the session's [`Turn`] and [`interactive::on_hook`]. A "needs you"
//! or a done is one `Write::NoticeQueued`, naming the repository by its name, never its path;
//! the channels' gap, coalescing and cap apply as to every notice. The turns are in memory: a
//! restart forgets them, and a prompt whose start was forgotten sends no done.
//!
//! A `started` hook call (#208) whose `source` is `startup` or `resume`, a person arriving,
//! passes the same checks and then answers the identity's items in Needs you, read from its
//! own store only (#2), as a `system_message` for the user: each `(item, seq)` once, so an
//! item that leaves Needs you and comes back is raised again. `clear`, `compact` and `fork`
//! raise nothing. Nothing is queued: the channels had the item's `needs_you` already. The
//! raised set is in memory, a decision: a daemon restart raises each unread item once more,
//! which is a second look, not a lost one.
//!
//! The [`Handle`] also holds the identity's notification drainer
//! ([`crate::notify_outbox`]), which delivers the notices its outbox queues. Its stop lets the
//! pass in flight land its send and its mark, at most [`STOP_DEADLINE`], so a message handed to
//! the service is not sent again at the next start for want of its mark.
//!
//! Adds and removes of one identity run one at a time ([`Handle`]), so a refused add never
//! deletes the entry of a channel another add just wrote. The secret is in no log line, error,
//! event or result. The credential store is called on the blocking pool: the OS may take its
//! time (a locked keychain, a D-Bus round trip).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError};

use bosun_api::notify::EVENTS;
use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    ChannelAdded, ChannelRemoved, ChannelStatus, ChannelTested, ChannelView, Channels, HookAnswer,
    HookParams, Method, NotifyStatus, method,
};
use bosun_notify::interactive::{self, Hook, Outcome, Turn};
use bosun_notify::secret::Secrets;
use bosun_notify::{Kinds, Notifier};
use bosun_store::{ChannelRow, NewChannel, NewNotice, Store, Write};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::api::{call, failed};
use crate::control::Control;
use crate::executor::{blocking, now_ms};
use crate::notify_outbox::{Drainer, Everyone, Memory, STOP_DEADLINE, Stop};
use crate::state::{Served, State};

/// The notification side of one identity: its credential store and the drainer of its
/// notification outbox ([`crate::notify_outbox`]).
#[derive(Debug)]
pub(crate) struct Handle {
    secrets: Arc<dyn Secrets>,
    /// Held across an add or a remove: its entry and its row change together.
    writes: tokio::sync::Mutex<()>,
    /// The daemon's control, for the kill switch: attached once the daemon has it.
    control: Arc<OnceLock<Control>>,
    /// The drainer's task and its stop; stopped at shutdown.
    drainer: StdMutex<Option<(JoinHandle<()>, Stop)>>,
    delivery: Arc<Memory>,
    /// The turn of each interactive session `notify.hook` saw, by session id, and when it was
    /// last seen: at most [`TURNS`], none unseen for [`TURN_AGE_MS`].
    turns: StdMutex<BTreeMap<String, (Turn, i64)>>,
    /// The Needs-you items a session start already raised, by item id and transition count.
    raised: StdMutex<BTreeSet<(String, u32)>>,
    /// The faults the tests throw into the drainer.
    #[cfg(test)]
    faults: Arc<crate::notify_outbox::Faults>,
}

impl Handle {
    /// The OS credential store; in tests, one in memory, so no test reaches the OS's.
    pub(crate) fn new() -> Self {
        #[cfg(test)]
        let secrets: Arc<dyn Secrets> = Arc::new(bosun_notify::secret::MemorySecrets::new());
        #[cfg(not(test))]
        let secrets: Arc<dyn Secrets> = Arc::new(bosun_notify::secret::OsSecrets::new());
        Self::with_secrets(secrets)
    }

    fn with_secrets(secrets: Arc<dyn Secrets>) -> Self {
        Self {
            secrets,
            writes: tokio::sync::Mutex::new(()),
            control: Arc::default(),
            drainer: StdMutex::new(None),
            delivery: Arc::default(),
            turns: StdMutex::default(),
            raised: StdMutex::default(),
            #[cfg(test)]
            faults: Arc::default(),
        }
    }

    /// A handle of `identity` whose drainer runs on `store`; `store`'s reader joins
    /// `everyone`.
    pub(crate) fn started(identity: &str, store: &Store, everyone: &Everyone) -> Self {
        #[cfg(feature = "synthetic-smoke")]
        if let Some(port) = crate::synthetic_smoke::port() {
            // The packaged fixture exercises inbound commands. Keep its outbox offline.
            return Self::with_secrets(crate::synthetic_smoke::secrets(port));
        }
        let handle = Self::new();
        handle.start(identity, store, everyone.clone());
        everyone
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(store.reader().clone());
        handle
    }

    /// Starts the drainer of `identity`'s outbox in `store`.
    fn start(&self, identity: &str, store: &Store, everyone: Everyone) {
        let task = Drainer {
            identity: identity.to_owned(),
            reader: store.reader().clone(),
            writer: store.writer().clone(),
            secrets: self.secrets.clone(),
            control: self.control.clone(),
            everyone,
            memory: self.delivery.clone(),
            #[cfg(test)]
            faults: self.faults.clone(),
        }
        .spawn();
        if let Some(old) = self
            .drainer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task)
        {
            // Before any send of this handle: nothing is in flight to wait for.
            old.0.abort();
        }
    }

    /// Gives the drainer the daemon's control: from now on the kill switch holds its sends.
    pub(crate) fn attach(&self, control: Control) {
        let _ = self.control.set(control);
    }

    /// Stops the drainer, before the store closes: the pass in flight ends, its send and its
    /// mark, and the loop with it; aborted only when that takes longer than [`STOP_DEADLINE`].
    pub(crate) async fn stop(&self) {
        let running = self
            .drainer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some((mut task, stop)) = running else {
            return;
        };
        // Mutant (`mutant_outbox_stop_aborts`): the stop aborts at once, a send in flight
        // delivered without its mark.
        if !bosun_mutant::mutant!("mutant_outbox_stop_aborts") {
            let _ = stop.send(true);
            if tokio::time::timeout(STOP_DEADLINE, &mut task).await.is_ok() {
                return;
            }
            crate::log::log!(
                "bosund: the notification drainer did not stop within {} s: aborted",
                STOP_DEADLINE.as_secs()
            );
        }
        task.abort();
        let _ = task.await;
    }

    /// The faults the tests throw into the drainer.
    #[cfg(test)]
    pub(crate) fn faults(&self) -> &Arc<crate::notify_outbox::Faults> {
        &self.faults
    }

    /// The identity's credential store.
    #[cfg(test)]
    pub(crate) fn secrets(&self) -> &Arc<dyn Secrets> {
        &self.secrets
    }

    async fn put(&self, entry: String, secret: String) -> Result<(), ErrorObject> {
        let secrets = self.secrets.clone();
        blocking(move || secrets.put(&entry, &secret))
            .await
            .map_err(failed)
    }

    pub(crate) async fn get(&self, entry: String) -> Result<Option<String>, ErrorObject> {
        let secrets = self.secrets.clone();
        blocking(move || secrets.get(&entry)).await.map_err(failed)
    }

    pub(crate) async fn present(&self, entry: String) -> Result<bool, ErrorObject> {
        // The value is dropped here, unread.
        Ok(self.get(entry).await?.is_some())
    }

    #[cfg(feature = "web")]
    pub(crate) fn delivery_hold(
        &self,
        row: &bosun_store::ChannelRoute,
        now: i64,
    ) -> Option<bosun_api::NotificationDeliveryHold> {
        use bosun_api::NotificationDeliveryHold;
        use bosun_notify::policy::{Pending, decide};

        if self
            .control
            .get()
            .is_some_and(Control::board_writes_stopped)
        {
            return Some(NotificationDeliveryHold::Paused);
        }
        self.delivery.delivery_hold(&row.name, now).or_else(|| {
            // A fresh event has no per-notice retry deadline. The gap can hold the entire channel.
            let fresh = Pending {
                id: 0,
                created_ms: now,
                retry_at_ms: None,
            };
            decide(&[fresh], row.last_sent_ms, row.min_gap_ms, now)
                .send
                .is_empty()
                .then_some(NotificationDeliveryHold::MinimumGap)
        })
    }

    async fn delete(&self, entry: String) -> Result<(), ErrorObject> {
        let secrets = self.secrets.clone();
        blocking(move || secrets.delete(&entry))
            .await
            .map_err(failed)
    }
}

/// The most interactive sessions whose turn is kept; the least recently seen go first.
const TURNS: usize = 1_000;

/// A session not seen for this long is forgotten.
const TURN_AGE_MS: i64 = 3 * 24 * 60 * 60 * 1_000;

/// The longest session id and `kind` a hook call may name.
const HOOK_FIELD_CAP: usize = 128;

/// The shortest prompt whose end is a done: [`interactive::DONE_AFTER`]; 200 ms in tests, as
/// the drainer's poll is shortened.
fn done_after_ms() -> i64 {
    if cfg!(test) {
        200
    } else {
        i64::try_from(interactive::DONE_AFTER.as_millis()).unwrap_or(i64::MAX)
    }
}

/// Whether `path` names a `..` component: refused before any comparison, as the Unix form of
/// [`bosun_core::canonical_path`] keeps it.
fn climbs(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "..")
}

/// Whether `path` lies under `root` by the platform's rules (case, separators).
fn under(path: &str, root: &std::path::Path) -> bool {
    !climbs(path)
        && root
            .to_str()
            .is_some_and(|root| bosun_core::repo_root(path, [root]).is_some())
}

/// The repository of `served` whose root holds `cwd`, by name; `None` when none does.
fn repo_of(served: &Served, cwd: &str) -> Option<String> {
    if climbs(cwd) {
        return None;
    }
    let repos = served.repos.snapshot();
    let root = bosun_core::repo_root(cwd, repos.list.iter().map(|(_, r)| r.key.as_str()))?;
    repos
        .list
        .iter()
        .find(|(_, r)| r.key == root)
        .map(|(name, _)| name.clone())
}

/// What a notice calls a directory no repository holds: its last segment, never the path.
fn dir_label(cwd: &str) -> String {
    cwd.split(['/', '\\'])
        .rfind(|s| !s.is_empty())
        .unwrap_or("repository")
        .to_owned()
}

/// The most items a session start names; the rest are counted.
const RAISED_NAMED: usize = 10;

/// What one hook call is.
enum Call {
    /// A turn's event, for the session's [`Turn`].
    Turn(Hook),
    /// The session started; `arriving` when a person did (`startup` or `resume`).
    Started { arriving: bool },
}

/// The [`Call`] of `p`, its fields checked.
fn reduce(p: &HookParams) -> Result<Call, ErrorObject> {
    let word = |s: &str| {
        !s.is_empty()
            && s.len() <= HOOK_FIELD_CAP
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !word(&p.session_id) {
        return Err(invalid(format!(
            "a session id is 1 to {HOOK_FIELD_CAP} of a-z, A-Z, 0-9, - and _"
        )));
    }
    let hook = match p.event.as_str() {
        "started" => {
            return Ok(Call::Started {
                arriving: matches!(p.source.as_deref(), Some("startup" | "resume")),
            });
        }
        "prompt" => Ok(Hook::Prompt),
        "waiting" => match p.kind.as_deref() {
            Some(kind) if word(kind) => Ok(Hook::Waiting {
                kind: kind.to_owned(),
            }),
            _ => Err(invalid(format!(
                "a waiting hook call names its kind: 1 to {HOOK_FIELD_CAP} of a-z, A-Z, 0-9, - \
                 and _"
            ))),
        },
        "stopped" => Ok(Hook::Stopped {
            background: p.background,
        }),
        other => Err(invalid(format!(
            "unknown hook event {other:?}; the known ones: prompt, waiting, stopped, started"
        ))),
    };
    hook.map(Call::Turn)
}

impl Handle {
    /// Applies `hook` of `session` at `now` to its turn and says what it is worth, with the
    /// turn's start; forgets the sessions unseen too long, or too many.
    fn on_hook(&self, session: &str, hook: &Hook, now: i64) -> (Outcome, Option<i64>) {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, (_, seen)| now.saturating_sub(*seen) < TURN_AGE_MS);
        let (turn, seen) = turns.entry(session.to_owned()).or_default();
        *seen = now;
        let outcome = interactive::on_hook(turn, hook, done_after_ms(), now);
        let began = turn.began_ms;
        while turns.len() > TURNS {
            let Some(oldest) = turns
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            turns.remove(&oldest);
        }
        (outcome, began)
    }
}

/// The message of a session start of `served`: its items in Needs you not raised before, oldest
/// first, now marked raised; `None` when there is none.
async fn raise(state: &State, served: &Served) -> Result<Option<String>, ErrorObject> {
    let mut items = Vec::new();
    // Mutant (`mutant_hook_raises_every_identity`): every served identity's items are read.
    let stores: Vec<&Served> = if bosun_mutant::mutant!("mutant_hook_raises_every_identity") {
        state.identities.values().collect()
    } else {
        vec![served]
    };
    for one in stores {
        items.extend(one.store.reader().items(false).await.map_err(failed)?);
    }
    let mut waiting: Vec<_> = items
        .into_iter()
        .filter_map(|stored| match stored.item.state {
            bosun_core::State::NeedsYou(reason) => Some((stored, reason)),
            _ => None,
        })
        .collect();
    waiting.sort_by_key(|(stored, _)| (stored.updated_ms, stored.item.id.0.clone()));
    let fresh: Vec<_> = {
        let mut raised = served
            .notify
            .raised
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        waiting
            .into_iter()
            .filter(|(stored, _)| {
                let key = (stored.item.id.0.clone(), stored.item.seq);
                // Mutant (`mutant_hook_raises_twice`): the raised set is ignored.
                raised.insert(key) || bosun_mutant::mutant!("mutant_hook_raises_twice")
            })
            .collect()
    };
    if fresh.is_empty() {
        return Ok(None);
    }
    let mut named = fresh
        .iter()
        .take(RAISED_NAMED)
        .map(|(stored, reason)| {
            format!(
                "{} ({})",
                stored.item.id.0,
                bosun_store::reason_name(*reason)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    if fresh.len() > RAISED_NAMED {
        let _ = write!(named, ", ... and {} more", fresh.len() - RAISED_NAMED);
    }
    Ok(Some(bosun_notify::text(&format!(
        "bosun {}: {} item(s) need you: {named}",
        served.name,
        fresh.len()
    ))))
}

/// `notify.hook` on `served`, the operator token checked.
async fn hook(state: &State, served: &Served, p: &HookParams) -> Result<HookAnswer, ErrorObject> {
    let call = reduce(p)?;
    // Mutant (`mutant_hook_any_transcript`): the transcript may lie anywhere.
    if !bosun_mutant::mutant!("mutant_hook_any_transcript")
        && !under(&p.transcript_path, &served.transcripts)
    {
        return Err(invalid(format!(
            "the session's transcript is not under identity {}'s Claude configuration directory",
            served.name
        )));
    }
    let repo = match repo_of(served, &p.cwd) {
        Some(repo) => repo,
        // Mutant (`mutant_hook_any_cwd`): a directory in none of the identity's repositories
        // notifies too.
        None if bosun_mutant::mutant!("mutant_hook_any_cwd") => dir_label(&p.cwd),
        // Another identity's session, under a shared Claude configuration directory.
        None => return Ok(HookAnswer::default()),
    };
    // Mutant (`mutant_hook_run_session_notifies`): a run's own session notifies.
    if !bosun_mutant::mutant!("mutant_hook_run_session_notifies")
        && served
            .store
            .reader()
            .is_run_session("claude", &p.session_id)
            .await
            .map_err(failed)?
    {
        return Ok(HookAnswer::default());
    }
    let hook = match call {
        Call::Turn(hook) => hook,
        Call::Started { arriving: false } => return Ok(HookAnswer::default()),
        Call::Started { arriving: true } => {
            return Ok(HookAnswer {
                system_message: raise(state, served).await?,
            });
        }
    };
    let now = now_ms();
    let (outcome, began) = served.notify.on_hook(&p.session_id, &hook, now);
    let (key, event, fact) = match outcome {
        Outcome::Nothing => return Ok(HookAnswer::default()),
        Outcome::NeedsYou { kind } => (
            format!("session_needs_you:{}:{now}", p.session_id),
            "session_needs_you",
            ("kind", kind),
        ),
        Outcome::Done { elapsed_ms } => (
            format!("session_done:{}:{}", p.session_id, began.unwrap_or(now)),
            "session_done",
            ("elapsed_s", (elapsed_ms / 1_000).to_string()),
        ),
    };
    let notice = NewNotice {
        key,
        event: event.to_owned(),
        repo,
        item: None,
        facts: BTreeMap::from([
            ("session".to_owned(), p.session_id.chars().take(8).collect()),
            (fact.0.to_owned(), fact.1),
        ]),
        at_ms: now,
    };
    served
        .store
        .writer()
        .write(vec![Write::NoticeQueued(notice)])
        .await
        .map_err(failed)?;
    Ok(HookAnswer::default())
}

/// The kinds a channel may have here: `fake` in tests only.
fn kinds() -> Kinds {
    Kinds { fake: cfg!(test) }
}

fn invalid(message: impl Into<String>) -> ErrorObject {
    ErrorObject::new(code::INVALID_PARAMS, message.into())
}

fn authorize(state: &State, operator: &str) -> Result<(), ErrorObject> {
    // Mutant (`mutant_notify_no_operator_token`): the writes take any caller.
    if bosun_mutant::mutant!("mutant_notify_no_operator_token") {
        return Ok(());
    }
    state.control.authorize(operator)
}

fn view(row: ChannelRow, secret_present: bool) -> ChannelView {
    ChannelView {
        name: row.name,
        // Mutant (`mutant_notify_view_unredacted`): the row's parameters are shown as they are.
        params: if bosun_mutant::mutant!("mutant_notify_view_unredacted") {
            row.params
        } else {
            bosun_notify::shown_params(&row.kind, &row.params)
        },
        kind: row.kind,
        events: row.events,
        min_gap_s: row.min_gap_ms / 1_000,
        secret_entry: row.secret_entry,
        secret_present,
        last_sent_ms: row.last_sent_ms,
    }
}

/// The live channel `name` of `served`.
async fn channel(served: &Served, name: &str) -> Result<ChannelRow, ErrorObject> {
    served
        .store
        .reader()
        .channels()
        .await
        .map_err(failed)?
        .into_iter()
        .find(|c| c.name == name)
        .ok_or_else(|| {
            invalid(format!(
                "identity {} has no notification channel named {name:?}",
                served.name
            ))
        })
}

/// The live channels of `served`, each with whether its secret is present.
async fn list(served: &Served) -> Result<Vec<ChannelView>, ErrorObject> {
    let mut views = Vec::new();
    for row in served.store.reader().channels().await.map_err(failed)? {
        let present = served.notify.present(row.secret_entry.clone()).await?;
        views.push(view(row, present));
    }
    Ok(views)
}

/// The category of a stored outbox failure. Senders format HTTP errors as `POST <url>: <status>`
/// followed by an optional description. Only the status token is used here.
fn failure_category(error: &str, dropped: bool) -> &'static str {
    if dropped {
        if error == "older than the maximum age of a notice" {
            "expired"
        } else {
            "terminal"
        }
    } else if error
        .strip_prefix("POST ")
        .and_then(|request| request.split_once(": "))
        .and_then(|(_, response)| response.split_ascii_whitespace().next())
        == Some("429")
    {
        "rate_limited"
    } else {
        "transient"
    }
}

async fn status(served: &Served) -> Result<NotifyStatus, ErrorObject> {
    let rows = served
        .store
        .reader()
        .channel_outboxes()
        .await
        .map_err(|_| failed("notification outbox status could not be read"))?;
    let now = now_ms();
    let mut channels = Vec::with_capacity(rows.len());
    for row in rows {
        let secret_present = served
            .notify
            .present(row.secret_entry)
            .await
            .map_err(|_| failed("notification credential presence could not be read"))?;
        // Mutant (`mutant_night_notify_raw_error`): the stored diagnostic reaches the caller.
        let last_failure = if bosun_mutant::mutant!("mutant_night_notify_raw_error") {
            row.last_error
        } else {
            row.last_error.as_deref().map(|error| {
                failure_category(error, row.last_error_dropped_ms.is_some()).to_owned()
            })
        };
        channels.push(ChannelStatus {
            name: row.name,
            kind: row.kind,
            secret_present,
            pending: row.pending,
            sent: row.sent,
            dropped: row.dropped,
            oldest_pending_age_ms: row
                .oldest_pending_ms
                .map(|oldest| now.saturating_sub(oldest).max(0)),
            next_retry_at_ms: row.next_retry_at_ms,
            last_failure,
        });
    }
    Ok(NotifyStatus {
        identity: served.name.clone(),
        channels,
    })
}

/// Checks the events of a new channel: at least one, each known, none twice.
fn check_events(events: &[String]) -> Result<(), ErrorObject> {
    if events.is_empty() {
        return Err(invalid(format!(
            "a channel gets at least one event of {}",
            EVENTS.join(", ")
        )));
    }
    for (i, event) in events.iter().enumerate() {
        if !EVENTS.contains(&event.as_str()) {
            return Err(invalid(format!(
                "unknown event {event:?}; the known ones: {}",
                EVENTS.join(", ")
            )));
        }
        if events[..i].contains(event) {
            return Err(invalid(format!("the event {event} is named twice")));
        }
    }
    Ok(())
}

/// The `notify.*` group.
// Long: one arm per method.
#[allow(clippy::too_many_lines)]
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    match name {
        method::NotifyChannelAdd::NAME => {
            call::<method::NotifyChannelAdd, _, _>(p, |p| async move {
                authorize(state, &p.operator)?;
                let served = state.identity(&p.identity)?;
                if !bosun_store::valid_channel_name(&p.name) {
                    return Err(invalid(format!(
                        "{:?} is not a channel name: 1 to 32 of a-z, 0-9 and -",
                        p.name
                    )));
                }
                check_events(&p.events)?;
                let min_gap_ms = p
                    .min_gap_s
                    .checked_mul(1_000)
                    .filter(|ms| i64::try_from(*ms).is_ok())
                    .ok_or_else(|| invalid("the minimum gap is too long"))?;
                bosun_notify::build(&p.kind, &p.params, p.secret.as_deref(), kinds())
                    .map_err(invalid)?;
                let _writes = served.notify.writes.lock().await;
                if channel(served, &p.name).await.is_ok() {
                    return Err(invalid(format!(
                        "identity {} has a channel named {} already: remove it first",
                        served.name, p.name
                    )));
                }
                // A fresh id per row: no other row, live or removed, shares the entry.
                let id = bosun_notify::entry_id().map_err(failed)?;
                let entry = bosun_notify::entry(&served.name, &p.name, &id);
                #[allow(unused_mut, reason = "the mutant below changes it")]
                let mut params = p.params.clone();
                // A kind with no secret writes no entry; its fresh name holds none from an
                // earlier channel.
                if let Some(secret) = &p.secret {
                    // Mutant (`mutant_notify_secret_in_row`): the secret goes into the row.
                    if bosun_mutant::mutant!("mutant_notify_secret_in_row") {
                        params.insert("secret".to_owned(), secret.clone());
                    }
                    served.notify.put(entry.clone(), secret.clone()).await?;
                }
                let at_ms = now_ms();
                let new = NewChannel {
                    name: p.name.clone(),
                    kind: p.kind.clone(),
                    params,
                    events: p.events.clone(),
                    min_gap_ms,
                    secret_entry: entry.clone(),
                    at_ms,
                };
                if let Err(e) = served
                    .store
                    .writer()
                    .write(vec![Write::ChannelAdded(new)])
                    .await
                {
                    if let Err(deleted) = served.notify.delete(entry.clone()).await {
                        crate::log::log!(
                            "bosund: identity {}: the entry {entry} of a channel not added \
                             stays in the credential store: {}",
                            served.name,
                            deleted.message
                        );
                    }
                    return Err(match e {
                        bosun_store::Error::Refused(why) => invalid(why),
                        other => failed(other),
                    });
                }
                crate::log::log!(
                    "bosund: identity {}: notification channel {} ({}) added",
                    served.name,
                    p.name,
                    p.kind
                );
                let row = channel(served, &p.name).await?;
                Ok(ChannelAdded {
                    identity: served.name.clone(),
                    channel: view(row, p.secret.is_some()),
                })
            })
            .await
        }
        method::NotifyChannelList::NAME => {
            call::<method::NotifyChannelList, _, _>(p, |p| async move {
                let served = state.identity(&p.identity)?;
                // Mutant (`mutant_notify_list_every_identity`): every served identity's
                // channels are listed.
                let channels = if bosun_mutant::mutant!("mutant_notify_list_every_identity") {
                    let mut all = Vec::new();
                    for other in state.identities.values() {
                        all.extend(list(other).await?);
                    }
                    all
                } else {
                    list(served).await?
                };
                Ok(Channels {
                    identity: served.name.clone(),
                    channels,
                })
            })
            .await
        }
        method::NotifyChannelStatus::NAME => {
            call::<method::NotifyChannelStatus, _, _>(p, |p| async move {
                status(state.identity(&p.identity)?).await
            })
            .await
        }
        method::NotifyTelegramHealth::NAME => crate::telegram_bot::health_rpc(state, p).await,
        method::NotifyChannelRemove::NAME => {
            call::<method::NotifyChannelRemove, _, _>(p, |p| async move {
                authorize(state, &p.operator)?;
                let served = state.identity(&p.identity)?;
                let _writes = served.notify.writes.lock().await;
                let row = channel(served, &p.name).await?;
                served.notify.delete(row.secret_entry.clone()).await?;
                served
                    .store
                    .writer()
                    .write(vec![Write::ChannelRemoved {
                        name: row.name.clone(),
                        at_ms: now_ms(),
                    }])
                    .await
                    .map_err(failed)?;
                crate::log::log!(
                    "bosund: identity {}: notification channel {} removed",
                    served.name,
                    row.name
                );
                Ok(ChannelRemoved {
                    identity: served.name.clone(),
                    name: row.name,
                })
            })
            .await
        }
        method::NotifyChannelTest::NAME => {
            call::<method::NotifyChannelTest, _, _>(p, |p| async move {
                authorize(state, &p.operator)?;
                let served = state.identity(&p.identity)?;
                let row = channel(served, &p.name).await?;
                let secret = served.notify.get(row.secret_entry.clone()).await?;
                let tested = |error: Option<String>| ChannelTested {
                    identity: served.name.clone(),
                    name: row.name.clone(),
                    accepted: error.is_none(),
                    error,
                };
                let notifier =
                    match bosun_notify::build(&row.kind, &row.params, secret.as_deref(), kinds()) {
                        Ok(notifier) => notifier,
                        Err(e) => return Ok(tested(Some(e))),
                    };
                drop(secret);
                let text = bosun_notify::text(&format!(
                    "bosun {}: test message from channel {}",
                    served.name, row.name
                ));
                let sent = blocking(move || send(&*notifier, &text)).await;
                Ok(tested(sent.err()))
            })
            .await
        }
        method::NotifyHook::NAME => {
            call::<method::NotifyHook, _, _>(p, |p| async move {
                authorize(state, &p.operator)?;
                let served = state.identity(&p.identity)?;
                hook(state, served, &p).await
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

/// Sends `text` on `notifier`; the error as a result says it.
fn send(notifier: &dyn Notifier, text: &str) -> Result<(), String> {
    notifier.send(text).map_err(|e| e.to_string())
}
