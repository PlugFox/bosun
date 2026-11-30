//! The quarantine of probed resource instances (#206, #8 "Leases"), the state the lease manager
//! keeps under its lock ([`crate::leases::Leases`]): a device that vanished during or right
//! after a run is refused until an operator clears it, since a retry after a hang is usually
//! another hang.
//!
//! - The state is per instance, not per identity: a device off the bus is off for every
//!   identity of the daemon. An instance is [`State::Watched`] from the end of an item's lease
//!   on it until its probe passes again, and [`State::Quarantined`] when it did not pass within
//!   the resource's `quarantine_grace`. Only an operator lifts a quarantine (`lease.clear`,
//!   `bosun lease clear <instance>`; a device that answers again stays quarantined); a watch
//!   ends at its probe's pass, and is never cleared. The lease model blocks
//!   a watched or quarantined instance, so no waiting item or command is granted it.
//! - What an identity may see ([`Quarantines::gate`]): the identity that quarantined it sees
//!   its last failing probe's detail (scrubbed and cut, as the probe returned it); every other
//!   identity, and a record of no identity, only the failure's word class (`exit <code>`,
//!   `timeout`, `cannot start`, `unreadable`). Each identity is told once per quarantine
//!   ([`Quarantines::tell`]); the identity that quarantined it is told by the watch itself.
//! - The quarantines are journalled to a file of their own beside the lease journal
//!   ([`quarantine_path`]), never into the lease journal: an older daemon reads only the
//!   journal's leases and rewrites it without the keys it does not know, so a quarantine kept
//!   there would be dropped by a downgrade and an upgrade. An older daemon never opens this file
//!   (nor enforces it). Its format is `{ "version": 1, "quarantines": [ { "instance",
//!   "since_ms", "at_ms", "item"?, "identity"?, "detail", "failure" } ] }`, written on every
//!   change with the journal's atomic replace. Watches are not stored: a daemon that stops
//!   mid-watch quarantines nothing, and the next daemon's claim probe still guards the device.
//! - A file that cannot be read, does not parse, or has another `version`, is moved to
//!   `<file>.corrupt` and fails closed ([`read`]): the manager quarantines every probed
//!   instance as `unreadable` until an operator clears it. A file is never written over while
//!   its bytes exist nowhere else: one that cannot be moved aside (on Windows, a file another
//!   process holds open) is held, and nothing is written to its path until a later save can
//!   rename it to `<file>.corrupt` (or it is gone). Meanwhile the quarantines live in memory
//!   only (an operator's clear lasts until a restart, which reads the file again); the file's
//!   records are never merged back, they stay in `<file>.corrupt` for the operator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bosun_core::ItemId;
use serde::{Deserialize, Serialize};

/// The quarantine file's format version.
pub(crate) const VERSION: u32 = 1;

/// The word class of the quarantines a file that cannot be read sets.
pub(crate) const UNREADABLE: &str = "unreadable";

/// The detail of the quarantines a file that cannot be read sets.
pub(crate) const UNREADABLE_DETAIL: &str = "the quarantine file could not be read";

/// The quarantine file beside the lease journal `journal`: its `.json` replaced by
/// `.quarantine.json` (`bosun.leases.json` -> `bosun.leases.quarantine.json`).
pub(crate) fn quarantine_path(journal: &Path) -> PathBuf {
    journal.with_extension("quarantine.json")
}

/// What an instance is, when it is not free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    /// An item's lease on it ended and its probe has not passed since.
    Watched {
        item: ItemId,
        identity: String,
        since_ms: i64,
    },
    /// Its probe did not pass within the grace: refused until an operator clears it.
    Quarantined(Record),
}

/// The watch of an instance after an item's lease on it ended: what a watch task ends or
/// quarantines, and only its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Watch {
    /// The item whose lease ended.
    pub(crate) item: ItemId,
    /// Its identity.
    pub(crate) identity: String,
    /// When the lease ended.
    pub(crate) since_ms: i64,
}

/// A quarantine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    /// When its watch began: the end of the lease.
    pub(crate) since_ms: i64,
    /// When it was quarantined.
    pub(crate) at_ms: i64,
    /// The item whose lease ended; `None` for a quarantine of an unreadable file.
    pub(crate) item: Option<ItemId>,
    /// The identity that quarantined it, the only one shown its detail.
    pub(crate) identity: Option<String>,
    /// The last failing probe's detail, as the probe returned it (scrubbed and cut).
    pub(crate) detail: String,
    /// Its word class: `exit <code>`, `timeout`, `cannot start` or `unreadable`.
    pub(crate) failure: String,
    /// The identities told of it; in memory only.
    pub(crate) told: BTreeSet<String>,
}

/// A quarantine as the file stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) instance: String,
    pub(crate) since_ms: i64,
    pub(crate) at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<String>,
    pub(crate) detail: String,
    pub(crate) failure: String,
}

impl Stored {
    /// The record it stores, told to no one yet but the identity that set it.
    pub(crate) fn record(&self) -> Record {
        Record {
            since_ms: self.since_ms,
            at_ms: self.at_ms,
            item: self.item.clone().map(ItemId::new),
            identity: self.identity.clone(),
            detail: self.detail.clone(),
            failure: self.failure.clone(),
            told: self.identity.iter().cloned().collect(),
        }
    }

    fn of(instance: &str, record: &Record) -> Self {
        Self {
            instance: instance.to_owned(),
            since_ms: record.since_ms,
            at_ms: record.at_ms,
            item: record.item.as_ref().map(|i| i.0.clone()),
            identity: record.identity.clone(),
            detail: record.detail.clone(),
            failure: record.failure.clone(),
        }
    }
}

/// The quarantine file's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct File {
    pub(crate) version: u32,
    pub(crate) quarantines: Vec<Stored>,
}

/// What kind of gate an instance is behind ([`Gate`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateKind {
    /// Watched after a lease ended.
    Watched,
    /// Quarantined, with its failure's word class.
    Quarantined { failure: String },
    /// A sampled device held for its heat (#11 B, [`crate::thermal`]): it cools by itself, so it
    /// is never told.
    Hot,
}

/// What keeps a card that needs an instance in Ready without probing it, as one identity may
/// see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Gate {
    pub(crate) kind: GateKind,
    /// When its watch began.
    pub(crate) since_ms: i64,
    /// `watched: ...`, or `quarantined: <detail>` for the identity that set it and
    /// `quarantined: <failure>` for every other.
    pub(crate) detail: String,
}

/// The detail of a watched instance's gate, the same for every identity.
pub(crate) const WATCHED_DETAIL: &str =
    "watched: its probe has not passed since a lease on it ended";

/// The watched and quarantined instances of one daemon.
#[derive(Debug, Default)]
pub(crate) struct Quarantines {
    states: BTreeMap<String, State>,
    /// Quarantines of the file whose instance the configuration no longer has: kept in the
    /// file, binding nothing.
    orphans: Vec<Stored>,
}

impl Quarantines {
    /// The state of `instance`; `None` when it is free.
    pub(crate) fn get(&self, instance: &str) -> Option<&State> {
        self.states.get(instance)
    }

    /// Marks `instance` watched after `item`'s lease of `identity` ended at `since_ms`.
    pub(crate) fn watch(&mut self, instance: &str, item: &ItemId, identity: &str, since_ms: i64) {
        self.states.insert(
            instance.to_owned(),
            State::Watched {
                item: item.clone(),
                identity: identity.to_owned(),
                since_ms,
            },
        );
    }

    /// Ends `instance`'s watch `watch`; whether it was that watch. Another watch of it (a later
    /// lease's), a quarantine, or no state is left as it is: a stale watch task ends nothing
    /// but its own.
    pub(crate) fn unwatch(&mut self, instance: &str, watch: &Watch) -> bool {
        // Mutant (`mutant_quarantine_stale_watch_unwatches`): any watch is ended.
        let own = match self.states.get(instance) {
            Some(State::Watched { .. })
                if bosun_mutant::mutant!("mutant_quarantine_stale_watch_unwatches") =>
            {
                true
            }
            Some(state) => is_watch(state, &watch.item, &watch.identity, watch.since_ms),
            None => false,
        };
        if own {
            self.states.remove(instance);
        }
        own
    }

    /// Quarantines the watched `instance` with `record`, when its watch is the one `record`
    /// comes from (its `item`, `identity` and `since_ms`); false otherwise (its watch ended or
    /// another began meanwhile), and nothing changes.
    pub(crate) fn quarantine(&mut self, instance: &str, record: Record) -> bool {
        let Some(state) = self.states.get_mut(instance) else {
            return false;
        };
        // Mutant (`mutant_quarantine_stale_watch_quarantines`): any watch is quarantined.
        let own = if bosun_mutant::mutant!("mutant_quarantine_stale_watch_quarantines") {
            matches!(state, State::Watched { .. })
        } else {
            match (&record.item, &record.identity) {
                (Some(item), Some(identity)) => is_watch(state, item, identity, record.since_ms),
                _ => false,
            }
        };
        if !own {
            return false;
        }
        *state = State::Quarantined(record);
        true
    }

    /// Sets a quarantine read from the file (or failed closed).
    pub(crate) fn insert(&mut self, instance: &str, record: Record) {
        self.states
            .insert(instance.to_owned(), State::Quarantined(record));
    }

    /// Keeps a quarantine of an instance the configuration no longer has.
    pub(crate) fn keep_orphan(&mut self, stored: Stored) {
        self.orphans.push(stored);
    }

    /// Clears `instance`'s quarantine; whether there was one. A watch is not cleared: it ends
    /// by itself within the grace.
    pub(crate) fn clear(&mut self, instance: &str) -> bool {
        if matches!(self.states.get(instance), Some(State::Quarantined(_))) {
            self.states.remove(instance);
            return true;
        }
        false
    }

    /// `instance`'s quarantine as `identity` may see it: when it began and what it shows that
    /// identity (the probe's detail, or the word class). `None` when it is not quarantined.
    pub(crate) fn quarantined(&self, instance: &str, identity: &str) -> Option<(i64, String)> {
        match self.states.get(instance)? {
            State::Quarantined(record) => {
                Some((record.since_ms, shown(record, identity).to_owned()))
            }
            State::Watched { .. } => None,
        }
    }

    /// `instance`'s watch or quarantine as `identity` may see it in `lease.list`: the detail
    /// and the item only to the identity that quarantined it.
    pub(crate) fn view(&self, instance: &str, identity: &str) -> Option<bosun_api::QuarantineView> {
        Some(match self.states.get(instance)? {
            State::Watched { since_ms, .. } => bosun_api::QuarantineView {
                state: "watched".to_owned(),
                since_ms: *since_ms,
                failure: None,
                detail: None,
                item: None,
            },
            State::Quarantined(record) => {
                // Mutant (`mutant_api_quarantine_detail_across_identities`): the detail and the
                // item go to every identity.
                let own = bosun_mutant::mutant!("mutant_api_quarantine_detail_across_identities")
                    || record.identity.as_deref() == Some(identity);
                bosun_api::QuarantineView {
                    state: "quarantined".to_owned(),
                    since_ms: record.since_ms,
                    failure: Some(record.failure.clone()),
                    detail: own.then(|| record.detail.clone()),
                    item: record.item.as_ref().filter(|_| own).map(|i| i.0.clone()),
                }
            }
        })
    }

    /// What keeps `identity`'s cards off `instance`, as `identity` may see it.
    pub(crate) fn gate(&self, instance: &str, identity: &str) -> Option<Gate> {
        match self.states.get(instance)? {
            State::Watched { since_ms, .. } => Some(Gate {
                kind: GateKind::Watched,
                since_ms: *since_ms,
                detail: WATCHED_DETAIL.to_owned(),
            }),
            State::Quarantined(record) => Some(Gate {
                kind: GateKind::Quarantined {
                    failure: record.failure.clone(),
                },
                since_ms: record.since_ms,
                detail: format!("quarantined: {}", shown(record, identity)),
            }),
        }
    }

    /// Whether `identity` is to be told of `instance`'s quarantine now: true once per
    /// quarantine and identity, never for the identity that set it.
    pub(crate) fn tell(&mut self, instance: &str, identity: &str) -> bool {
        match self.states.get_mut(instance) {
            Some(State::Quarantined(record)) => record.told.insert(identity.to_owned()),
            _ => false,
        }
    }

    /// The quarantines as the file stores them, by instance; the orphans after them.
    pub(crate) fn stored(&self) -> Vec<Stored> {
        self.states
            .iter()
            .filter_map(|(instance, state)| match state {
                State::Quarantined(record) => Some(Stored::of(instance, record)),
                State::Watched { .. } => None,
            })
            .chain(self.orphans.iter().cloned())
            .collect()
    }

    /// The file of the quarantines.
    pub(crate) fn file(&self) -> File {
        File {
            version: VERSION,
            quarantines: self.stored(),
        }
    }
}

/// Whether `state` is the watch of `item`'s lease of `identity` that ended at `since_ms`.
fn is_watch(state: &State, item: &ItemId, identity: &str, since_ms: i64) -> bool {
    matches!(
        state,
        State::Watched { item: i, identity: who, since_ms: since }
            if i == item && who == identity && *since == since_ms
    )
}

/// What `record` shows `identity`: its probe's detail to the identity that quarantined it, its
/// word class to every other.
fn shown<'a>(record: &'a Record, identity: &str) -> &'a str {
    // Mutant (`mutant_leases_quarantine_detail_across_identities`): every identity is shown the
    // probe's detail.
    let own = bosun_mutant::mutant!("mutant_leases_quarantine_detail_across_identities")
        || record.identity.as_deref() == Some(identity);
    if own { &record.detail } else { &record.failure }
}

/// What [`read`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Loaded {
    /// No file: no quarantine.
    Absent,
    /// The file's quarantines.
    Read(Vec<Stored>),
    /// The file could not be read: it fails closed. `kept`: its bytes are safe in
    /// `<file>.corrupt` (moved or copied there), so the file may be written anew; otherwise it
    /// is held, never written over until it can be moved aside.
    Unreadable { kept: bool },
}

/// Reads the quarantine file at `path`. A file that cannot be read, does not parse, or has
/// another `version` is [`Loaded::Unreadable`]: it is moved to `<file>.corrupt` (a file that
/// does not parse: a rename, else a copy of its bytes; one that cannot be read: a rename only,
/// there are no bytes to copy), and `kept` says whether that succeeded.
pub(crate) fn read(path: &Path) -> Loaded {
    let aside = crate::leases::corrupt_path(path);
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Absent,
        Err(e) => {
            let kept = match std::fs::rename(path, &aside) {
                Ok(()) => {
                    crate::log::log!(
                        "bosund: the quarantine file {} cannot be read ({e}), it is moved to {} \
                         and every probed resource is quarantined",
                        path.display(),
                        aside.display()
                    );
                    true
                }
                Err(keep) => {
                    crate::log::log!(
                        "bosund: the quarantine file {} cannot be read ({e}) nor moved to {} \
                         ({keep}); it is held: it is not written until it can be moved aside, \
                         and every probed resource is quarantined",
                        path.display(),
                        aside.display()
                    );
                    false
                }
            };
            return Loaded::Unreadable { kept };
        }
    };
    match parse(&bytes) {
        Ok(stored) => Loaded::Read(stored),
        Err(e) => {
            let kept = match crate::leases::move_aside(path, &aside, &bytes) {
                Ok(()) => {
                    crate::log::log!(
                        "bosund: the quarantine file {} cannot be read, it is moved to {} and \
                         every probed resource is quarantined: {e}",
                        path.display(),
                        aside.display()
                    );
                    true
                }
                Err(keep) => {
                    crate::log::log!(
                        "bosund: the quarantine file {} cannot be read ({e}) nor kept as {}: \
                         {keep}; it is held: it is not written until it can be moved aside, and \
                         every probed resource is quarantined",
                        path.display(),
                        aside.display()
                    );
                    false
                }
            };
            Loaded::Unreadable { kept }
        }
    }
}

/// The quarantines of a file's `bytes`.
fn parse(bytes: &[u8]) -> Result<Vec<Stored>, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let version = value.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(VERSION)) {
        return Err(format!("version {version:?}, not {VERSION}"));
    }
    let file: File = serde_json::from_value(value).map_err(|e| e.to_string())?;
    Ok(file.quarantines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_sits_beside_the_lease_journal() {
        assert_eq!(
            quarantine_path(Path::new("x/bosun.leases.json")),
            Path::new("x/bosun.leases.quarantine.json")
        );
    }

    #[test]
    fn a_file_of_another_version_does_not_parse() {
        assert!(parse(br#"{"version": 2, "quarantines": []}"#).is_err());
        assert!(parse(br#"{"quarantines": []}"#).is_err());
        assert_eq!(
            parse(br#"{"version": 1, "quarantines": []}"#),
            Ok(Vec::new())
        );
    }

    fn watch_of(item: &str, identity: &str, since_ms: i64) -> Watch {
        Watch {
            item: ItemId::new(item),
            identity: identity.to_owned(),
            since_ms,
        }
    }

    fn record_of(watch: &Watch) -> Record {
        Record {
            since_ms: watch.since_ms,
            at_ms: watch.since_ms + 60_000,
            item: Some(watch.item.clone()),
            identity: Some(watch.identity.clone()),
            detail: "exit 1: no device".to_owned(),
            failure: "exit 1".to_owned(),
            told: BTreeSet::new(),
        }
    }

    /// A watch task ends or quarantines its own watch only (#206): a stale task (another item,
    /// identity or start) changes nothing. `mutant_quarantine_stale_watch_quarantines` and
    /// `mutant_quarantine_stale_watch_unwatches` act on any watch.
    #[test]
    fn a_watch_is_ended_or_quarantined_only_by_its_own_watch() {
        let mut quarantines = Quarantines::default();
        let first = watch_of("demo#1", "test", 1_000);
        quarantines.watch("rig", &first.item, &first.identity, first.since_ms);
        let watched = quarantines.get("rig").cloned();
        assert!(!quarantines.quarantine("rig", record_of(&watch_of("demo#1", "test", 500))));
        assert_eq!(quarantines.get("rig").cloned(), watched);
        assert!(!quarantines.unwatch("rig", &watch_of("demo#2", "test", 1_000)));
        assert!(!quarantines.unwatch("rig", &watch_of("demo#1", "other", 1_000)));
        assert_eq!(quarantines.get("rig").cloned(), watched);
        assert!(quarantines.unwatch("rig", &first));
        assert_eq!(quarantines.get("rig"), None);

        let second = watch_of("demo#2", "test", 2_000);
        quarantines.watch("rig", &second.item, &second.identity, second.since_ms);
        assert!(!quarantines.quarantine("rig", record_of(&first)));
        assert!(matches!(
            quarantines.get("rig"),
            Some(State::Watched { .. })
        ));
        assert!(quarantines.quarantine("rig", record_of(&second)));
        assert!(matches!(
            quarantines.get("rig"),
            Some(State::Quarantined(_))
        ));
        assert!(!quarantines.unwatch("rig", &first));
        assert!(!quarantines.unwatch("rig", &second));
        assert!(matches!(
            quarantines.get("rig"),
            Some(State::Quarantined(_))
        ));
    }
}
