//! The `lease.*` methods (#8, "Leases"; E15, E16): a person's command takes the leases items
//! take, through `bosun with <resource>... -- <command>`.
//!
//! # The holder
//!
//! The holder of a command's lease is its process: [`AcquireParams::pid`] names it (the CLI
//! itself), and the daemon reads that process's start time itself, so a pid reused by another
//! process is another holder. A pid that is not running is refused. The lease is released by
//! `lease.release`, or by the daemon once the process is gone: before it serves either method,
//! and on every tick of a loop.
//!
//! # Polling
//!
//! The first `lease.acquire` of a pid files its request; every later call with the same pid and
//! the same set only reports whether it is granted yet (the CLI polls). A different set for a
//! pid that already holds or waits is refused, and so are unknown resource names (with the
//! names) and a repository-scope resource without [`AcquireParams::repo`]. The wait is written
//! to the store of [`AcquireParams::identity`], with no item.
//!
//! A request for a quarantined instance (#206: a probed device that did not answer within its
//! grace after a run) is refused with [`crate::rpc::code::FAILED`], and nothing is filed: the
//! message names the instance, since when it is quarantined, and why, as the identity may see
//! it (the probe's detail to the identity that quarantined it, the word class to every other),
//! and says that an operator clears it with `bosun lease clear <instance>`. A request that
//! already waits when its instance is quarantined is withdrawn and refused at its next poll. A
//! **watched** instance (a lease on it just ended, its probe has not passed yet) is not refused:
//! the request waits, and is granted when the watch ends with a pass.
//!
//! # What a caller learns
//!
//! Machine-scope resources are shared across identities: the reply says only whether the
//! caller's own request is granted, never who holds a resource.
//!
//! # `lease.clear`
//!
//! Lifts the quarantine of an instance ([`ClearParams::resource`]), the only way one ends: a
//! device that answers again stays quarantined until an operator clears it. The instance must
//! be one the identity can lease, as `lease.list` lists it; any other is refused with
//! [`crate::rpc::code::INVALID_PARAMS`]. An instance that is only watched, or not quarantined
//! at all, is not cleared ([`ClearResult::cleared`] is `false`): a watch ends by itself within
//! the grace.
//!
//! # The operator token
//!
//! `lease.acquire`, `lease.release` and `lease.clear` take the operator token, as
//! `control.pause` does ([`crate::control`]): an agent session, which does not have it, cannot
//! take a lease or clear a quarantine this way. Without the current
//! token a call is refused with [`crate::rpc::code::UNAUTHORIZED`].
//!
//! # `lease.list`
//!
//! What the Resources tab shows (#8): every resource instance the identity can lease (the
//! machine-scope ones, its own identity-scope ones, those of its repositories) with its
//! holders and how many requests wait for it, and the identity's worktrees that are on disk or
//! quarantined. It reads only and takes no token.
//!
//! A holder is shown as `item <id>` or `bosun with <pid>` only when it is an item of one of
//! the identity's repositories or a command that named the identity; any other holder is the
//! word [`BUSY`] and nothing else (machine-scope resources are shared across identities, and
//! "busy" is all one identity learns of another through them). The same holds for
//! [`WaitingFor::holders`] in `status.overview` and `item.get`.
//!
//! An instance that is watched or quarantined (#206) carries [`ResourceView::quarantine`]. Its
//! state, since when, and the failure's word class (`exit <code>`, `timeout`, `cannot start`,
//! `unreadable`) are shown to every identity; the probe's detail and the item whose lease
//! ended only to the identity that quarantined it: another identity learns the word class,
//! never the detail or the item. In `status.overview` and `item.get` such an instance counts as
//! full, and [`WaitingFor::quarantine`] says why the item waits for it.

/// What another identity's holder is shown as.
pub const BUSY: &str = "busy";

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AcquireParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    /// The identity whose store records the wait, and whose instances of `identity`-scope
    /// resources are asked for.
    pub identity: String,
    /// A repository of the identity, by its name in the configuration: its instances of
    /// `repository`-scope resources. Required when one is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The resources by their names in the configuration (`[resource.<name>]`).
    pub resources: Vec<String>,
    /// The process that holds the lease: the caller itself.
    pub pid: u32,
}

/// Result of `lease.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AcquireResult {
    /// The whole set is held; `false`: the request waits.
    pub granted: bool,
}

/// Params of `lease.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    /// The process whose lease is released and whose request is withdrawn.
    pub pid: u32,
}

/// Result of `lease.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseResult {
    /// The process held or waited for something; releasing nothing is not an error.
    pub released: bool,
}

/// Result of `lease.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Resources {
    pub identity: String,
    /// Every resource instance the identity can lease, by instance name.
    pub resources: Vec<ResourceView>,
    /// The identity's worktrees that are `created` or `quarantined`, in the order they were
    /// made.
    pub worktrees: Vec<WorktreeView>,
}

/// One resource instance and who holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResourceView {
    /// The instance: `<name>` for the machine scope, `<name>/<identity>`, `<name>/<repo>`.
    pub name: String,
    /// `[resource.<name>] kind`.
    pub kind: String,
    /// How many holders may hold it at once.
    pub capacity: u64,
    /// `machine`, `identity` or `repository`.
    pub scope: String,
    /// Its holders: `item <id>`, `bosun with <pid>`, or [`BUSY`] for another identity's.
    pub holders: Vec<String>,
    /// The requests waiting for it.
    pub waiting: u64,
    /// Its watch or quarantine (#206); absent when it is neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<QuarantineView>,
    /// A sampled device's last reading (#11 B, `[resource.<name>.adb]`); absent until it is
    /// first sampled. It names no holder, so every identity that sees the instance sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<DeviceReadingView>,
    /// A sampled device held for its heat (#11 B, `[resource.<name>.adb.limit.<metric>]`): the
    /// reading at or above its `hold`, such as `hot: battery 42.1 C at or above 42.0 C`. No new
    /// lease is granted on it until it cools; absent when it is not hot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot: Option<String>,
}

/// A sampled device's last reading (#11 B): taken over adb while an item holds the
/// device, or while it is hot after its release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceReadingView {
    /// When it was taken.
    pub at_ms: i64,
    /// `device` (it answered) or `lost` (it did not: unplugged, offline, unauthorized, timed
    /// out).
    pub state: String,
    /// For a device, its metrics in one line: `battery 36.1 C 82%, zones max 43.5 C, thermal
    /// status 1, cpu 1805 MHz, memory 3021 of 7682 MB available`, each part left out when the
    /// device does not give it; for a lost one, what adb said.
    pub summary: String,
    /// The adb call's wall time, in ms: the sampling's own cost.
    pub took_ms: u64,
    /// The sample period, in ms.
    pub every_ms: u64,
}

/// A watched or quarantined resource instance (#206), as one identity may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuarantineView {
    /// `watched` (a lease on it ended and its probe has not passed since) or `quarantined`
    /// (its probe did not pass within the grace; refused until an operator clears it).
    pub state: String,
    /// When its watch began: the end of the lease.
    pub since_ms: i64,
    /// The failure's word class: `exit <code>`, `timeout`, `cannot start` or `unreadable`.
    /// Absent while it is watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The last failing probe's detail; only for the identity that quarantined it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The item whose lease ended; only for the identity that quarantined it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// Params of `lease.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClearParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    /// The identity that clears it: the instance must be one it can lease.
    pub identity: String,
    /// The instance, as `lease.list` names it: `<name>`, `<name>/<identity>` or `<name>/<repo>`.
    pub resource: String,
}

/// Result of `lease.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClearResult {
    /// The instance was quarantined and is now free; `false`: it was not quarantined (free, or
    /// only watched).
    pub cleared: bool,
}

/// A worktree on disk, or quarantined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorktreeView {
    pub item: String,
    pub path: String,
    /// `item` (the item's checkout) or `verdict` (a verdict's throwaway checkout).
    pub kind: String,
    /// `created` or `quarantined`.
    pub state: String,
    /// Its size on disk when it was last measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// A quarantined worktree: the file that blocked its removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<String>,
}

/// A full resource instance an item's request waits for, in `status.overview` and `item.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitingFor {
    /// The instance, as in [`ResourceView::name`].
    pub resource: String,
    /// Its holders, as in [`ResourceView::holders`].
    pub holders: Vec<String>,
    /// `watched` or `quarantined` when the instance is (#206), or `hot` for a device held for
    /// its heat (#11 B): it counts as full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<String>,
}
