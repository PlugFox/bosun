//! `status.overview` (#4, #70): what the Overview tab and `bosun status` show of one identity.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Wide;

/// Read the full post-batch check for one exact commit of a named repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchCheckParams {
    pub identity: String,
    pub repo: String,
    /// The full SHA-1 or SHA-256 Git object ID.
    pub commit: String,
}

/// Full post-batch check status scoped to a repository of the requested identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchCheckStatus {
    /// The requested commit, in lowercase.
    pub commit: String,
    /// Its latest attempt. Absent if that exact commit has never been checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<BatchCheckView>,
    /// The repository's latest queued attempt, which may belong to another commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<BatchCheckView>,
    /// The newest commit in queue order whose full check published a pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_commit: Option<String>,
}

/// Observe the local landing tip of an explicitly selected repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CurrentBatchCheckParams {
    pub identity: String,
    pub repo: String,
}

/// Verification of the local landing tip and the repository's separate batch history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CurrentBatchCheckStatus {
    pub state: CurrentBatchCheckState,
    /// The full local target commit, using HEAD when no landing target is configured.
    pub current_commit: Option<String>,
    /// The latest attempt for that exact commit, if recorded.
    pub check: Option<BatchCheckView>,
    /// The latest queued attempt in the repository, regardless of commit.
    pub last_attempt: Option<BatchCheckView>,
    /// The newest commit in queue order whose full check published a pass.
    pub last_successful_commit: Option<String>,
}

/// How to interpret the exact tip and its check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CurrentBatchCheckState {
    /// No full check recipe is configured. The tip and any recorded history are still visible.
    Disabled,
    /// The configured local target or HEAD could not be resolved to a commit.
    UnknownTip,
    /// The tip has no recorded attempt and was not marked skipped.
    Unchecked,
    /// The tip was skipped when another landing was selected for the batch.
    Skipped,
    /// An exact attempt is available in `check`, with its own lifecycle state.
    Checked,
}

/// One full post-batch check attempt with its lifecycle and timestamps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchCheckView {
    pub commit: String,
    pub state: BatchCheckState,
    pub queued_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<i64>,
    /// Bounded diagnostic from the check's outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Only a completed full check can publish a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BatchCheckState {
    Queued,
    InProgress,
    Passed,
    Failed,
    Interrupted,
}

/// Result of `status.overview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Overview {
    pub identity: String,
    pub daemon_version: String,
    /// When the daemon started.
    pub started_ms: i64,
    /// The daemon's clock when it answered: the `since_ms` of each item is against it.
    pub now_ms: i64,
    /// The kill switch is thrown (daemon-wide).
    pub killed: bool,
    /// Every repository of the identity is paused by hand.
    pub paused: bool,
    /// The daily cap parks the identity's queue until this time (local midnight).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_cap_until_ms: Option<i64>,
    /// The identity's accounts (one per provider) with a known limit window, a limit hold in
    /// force, or a reserve (#10); absent when none. Only this identity's own accounts (#2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountLimit>,
    /// The identity's session slots (#10): how many items of its repositories may be in
    /// flight at once and how many are. Absent before any loop of the identity runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<SessionSlots>,
    /// The identity's event stream: a client that subscribes with this epoch and
    /// `from_seq = head + 1` misses nothing published after this answer.
    pub events: StreamStatus,
    /// Each repository of the identity, by name.
    pub repos: Vec<RepoOverview>,
}

/// An identity's session slots (#9, #10): the strict repository priority's limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSlots {
    /// `identity.<name>.sessions`, as the identity's loops last reported it.
    pub limit: u32,
    /// The slots held now: items of the identity in flight. It can exceed `limit` after a
    /// restart under a lowered limit, until enough of them have left their loops.
    pub held: u32,
}

/// Where an identity's event stream stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamStatus {
    /// The daemon's epoch (#69).
    pub epoch: String,
    /// The sequence of the last event published; 0 before the first.
    pub head: u64,
    /// Subscribers connected now.
    pub subscribers: u64,
}

/// An account of the identity (one provider) with a limit window, a limit hold, or a reserve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AccountLimit {
    /// The runner's provider, such as `claude` or `codex`.
    pub provider: String,
    /// The window limit holds every repository of the identity that runs this provider until
    /// this time; absent when it holds nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until_ms: Option<i64>,
    /// Its windows seen at their limit that reset after `now_ms`, by reset, then kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<LimitWindowView>,
    /// The account's reserve (#10), when the identity configures one: the share of its window
    /// runs leave for interactive work; absent without a reserve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve: Option<ReserveView>,
}

/// The reserve of an account (#10): runs stop once every session of the account has used the
/// window's size less the share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReserveView {
    /// The share of the window, in percent, that runs may not consume, as configured.
    pub share_pct: u8,
    /// The kind of the window the figure is of (`five_hour`, `seven_day`, or e.g. `300m`);
    /// absent while no window is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The window's size in eqv, learned by bosun from the spend between a window's start and
    /// the provider's refusal; present once learned for Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_eqv: Option<Wide>,
    /// The eqv of every session of the account in a learned window, otherwise 0.
    pub used_eqv: Wide,
    /// What runs may reach: the size less the share; 0 while the size is not learned.
    pub limit_eqv: Wide,
    /// The current figure for a window whose used share Codex reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<ReportedReserve>,
    /// The reserve holds every repository of the identity that runs this provider.
    pub held: bool,
}

/// A reserve figure based on the provider's reported used share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReportedReserve {
    /// The length of the window, in minutes.
    pub window_minutes: u32,
    /// The used share in percent, to two decimal places.
    pub used_pct: f64,
    /// The percentage of the window that runs may use.
    pub limit_pct: u32,
    /// The time at which the window resets, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_ms: Option<i64>,
    /// The time of the rollout line that reported the used share.
    pub observed_ms: i64,
}

/// A provider window seen at its limit (#10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitWindowView {
    /// The window's kind as stored: `five_hour`, `seven_day`, `other`.
    pub kind: String,
    /// When bosun first saw the window at its limit (the provider reports only the reset).
    pub start_ms: i64,
    /// When the window resets.
    pub reset_ms: i64,
    /// `reported` (parsed from the provider's output) or `inferred`.
    pub source: String,
}

/// One repository of the Overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoOverview {
    /// Its name in the configuration.
    pub repo: String,
    /// Its checkout as configured.
    pub path: String,
    /// Its queue's kind: `local_file`, `projects_v2`, `board`, or `none` when it has no queue.
    pub queue: String,
    /// Where its queue is, as the daemon read it at start: the local file's path as
    /// configured, or `<owner>/<number>` of a Projects v2 board. The identity's own board
    /// has no source. `bosun doctor` compares it with the configuration (#186).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_source: Option<String>,
    /// `working` while an item of the repository is in flight, else `idle`.
    pub state: String,
    /// The hold in force on the repository, strongest first: `kill`, `pause`, `limit`,
    /// `reserve`, `daily_cap`; absent when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// Paused by the fast-death breaker (#7): why, until `bosun resume`. Absent when not
    /// tripped; a daemon restart lifts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tripped: Option<String>,
    /// The item in flight (claimed, running, parked, verifying or landing), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentItem>,
    /// The last verdict run that finished in the repository: of the item in flight, else of
    /// the item updated last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verdict: Option<LastVerdict>,
    /// The Ready cards that wait on an open blocker (#5) or a failing resource probe (#205),
    /// as the loop's last plan left them: the blocked ones in board order, then the ones that
    /// wait on a probe, in board order. Absent when none waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<WaitingCard>,
    /// `repo.<name>.priority` (#9, #10): higher claims first among the identity's
    /// repositories; ties by name. Default 0.
    #[serde(default)]
    pub priority: u32,
    /// Its session slot (#10): `held` while its loop holds one, `waiting` while it would
    /// claim but a slot is not granted; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// A Ready card that is not claimed because a blocker of it is open (#5) or a resource it
/// would lease fails its probe (#205).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitingCard {
    /// The waiting card's item id, `<repo>#<card>`.
    pub item: String,
    /// Its open blockers, in its `blocked-by` order; empty when it waits only on a probe.
    pub blockers: Vec<OpenBlocker>,
    /// The resources it would lease whose probe fails, as its own identity probed them.
    /// Absent when it waits on no probe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unhealthy: Vec<UnhealthyResource>,
}

/// A resource instance whose probe fails, as one identity probed it (#205): another
/// identity's result is never shown (#2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnhealthyResource {
    /// The instance the identity leases: `<name>`, `<name>/<identity>` or `<name>/<repo>`.
    pub resource: String,
    /// When the first probe of its failing streak ended.
    pub since_ms: i64,
    /// What the last failing probe said.
    pub detail: String,
}

/// An open `blocked-by` blocker of a waiting card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenBlocker {
    /// The blocker's item id, `<repo>#<card>`.
    pub item: String,
    /// Its state in the store (`needs_you`, `running`, ...); absent when the store has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// The item a repository is working on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CurrentItem {
    pub item: String,
    /// Its state (`claimed`, `running`, `parked`, `verifying`, `landing`).
    pub state: String,
    /// The park reason, for `parked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The current attempt; 0 before the first.
    pub attempt: u32,
    /// When it entered its state: the time in state is `now_ms - since_ms`.
    pub since_ms: i64,
    /// While its lease request is not granted: the full resource instances it waits for, each
    /// with its holders (another identity's holder is `busy`, see [`crate::lease`]). Absent
    /// when it waits for nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<crate::WaitingFor>,
}

/// A verdict run that finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastVerdict {
    pub item: String,
    pub attempt: u32,
    pub run: u32,
    /// `pass`, `fail` or `timeout`.
    pub result: String,
    pub ended_ms: i64,
}
