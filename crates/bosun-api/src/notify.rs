//! The `notify.channel.*` methods (#9, the decision on channels): the notification channels of
//! an identity, kept in its own database and managed through the API, not `config.toml`.
//!
//! # Identities
//!
//! Every method names an identity and works on that identity's channels and credential-store
//! entries only: another identity's channel is never listed, removed or tested, and a name is
//! unique within one identity only. There is no channel shared across identities (#2).
//!
//! # The secret
//!
//! A channel's secret (a bot token, a signing key) is sent once, in
//! [`ChannelAddParams::secret`], and the daemon stores it in the OS credential store under
//! [`ChannelView::secret_entry`] (`notify/<identity>/<name>/<id>`, the id random per row; an
//! older row's has none; service `bosun`). It is in no row,
//! log line, error, event or result; [`ChannelView::secret_present`] says only whether the
//! entry is there. The `Debug` form of [`ChannelAddParams`] hides it.
//!
//! # The operator token
//!
//! `notify.channel.add`, `notify.channel.remove` and `notify.channel.test` take the operator
//! token, as `control.pause` does ([`crate::control`]); without the current one a call is
//! refused with [`crate::rpc::code::UNAUTHORIZED`] and changes nothing. `notify.channel.list`
//! and `notify.channel.status` read only and take none.
//!
//! # Content
//!
//! # Interactive sessions
//!
//! `notify.hook` takes one hook call of an interactive session (one a person runs in their own
//! terminal, outside any run), already reduced by `bosun hook` to [`HookParams`]: which
//! session, where, and what happened, never the prompt, the assistant's message or a tool's
//! input. The daemon keeps the session's turn and, by `bosun_notify::interactive`, queues a
//! `session_needs_you` or a `session_done` notice on the identity's channels; it sends nothing
//! itself. It takes the operator token. A transcript outside the identity's Claude
//! configuration directory is refused; a session whose working directory is in none of the
//! identity's repositories, and a run's own session, queue nothing.
//!
//! # Content
//!
//! Messages are plain text, redacted and capped, and carry ids, states and numbers (#208).
//! `notify.channel.test` sends `bosun <identity>: test message from channel <name>`, now and
//! outside any outbox.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Opt-in result of a repository's post-batch verification.
pub const REPO_BATCH_RESULT: &str = "repo_batch_result";

/// The events a channel can get.
pub const EVENTS: &[&str] = &[
    "needs_you",
    "repo_paused",
    "ready_drained",
    "resource_unhealthy",
    "session_needs_you",
    "session_done",
    REPO_BATCH_RESULT,
];

/// Params of `notify.channel.add`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelAddParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    pub identity: String,
    /// The channel's name within the identity: 1 to 32 of `a-z`, `0-9` and `-`.
    pub name: String,
    /// The channel's kind.
    pub kind: String,
    /// The kind's non-secret parameters (a chat id, a URL). An unknown key is refused.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// The events it gets, each one of [`EVENTS`]; at least one.
    pub events: Vec<String>,
    /// The least time between two of its messages, in seconds.
    pub min_gap_s: u64,
    /// The secret, for a kind that needs one; stored in the OS credential store only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

impl fmt::Debug for ChannelAddParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelAddParams")
            .field("operator", &"<hidden>")
            .field("identity", &self.identity)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("params", &self.params)
            .field("events", &self.events)
            .field("min_gap_s", &self.min_gap_s)
            .field("secret", &self.secret.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

/// Params of `notify.channel.remove` and `notify.channel.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    pub identity: String,
    /// The channel, by name.
    pub name: String,
}

/// One live channel of the identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelView {
    pub name: String,
    pub kind: String,
    /// Its non-secret parameters.
    pub params: BTreeMap<String, String>,
    /// The events it gets.
    pub events: Vec<String>,
    /// The least time between two of its messages, in seconds.
    pub min_gap_s: u64,
    /// The credential-store entry of its secret (service `bosun`): a name, never the secret.
    pub secret_entry: String,
    /// Whether the credential store holds that entry.
    pub secret_present: bool,
    /// When its last message went out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_ms: Option<i64>,
}

/// Result of `notify.channel.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Channels {
    pub identity: String,
    /// Its live channels, by name.
    pub channels: Vec<ChannelView>,
}

/// Result of `notify.channel.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotifyStatus {
    pub identity: String,
    /// Its live channels, by name. An empty list means no channel is configured.
    pub channels: Vec<ChannelStatus>,
}

/// Selects one event in a repository served by the identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationRoutingParams {
    pub identity: String,
    pub repo: String,
    /// One of the outbound notification events.
    pub event: String,
}

/// Maximum number of retained outbox entries returned for a repository.
pub const NOTIFICATION_HISTORY_LIMIT: u32 = 20;

/// Selects a repository served by the identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationHistoryParams {
    pub identity: String,
    pub repo: String,
}

/// Retained delivery evidence for the selected repository and supported outbound events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationHistory {
    pub identity: String,
    pub repo: String,
    /// One entry per retained notice and channel, newest first with a stable tie break.
    /// An empty list means there is no retained evidence for this scope.
    #[schemars(length(max = NOTIFICATION_HISTORY_LIMIT))]
    pub entries: Vec<NotificationHistoryEntry>,
}

/// The safe projection of one outbox entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationHistoryEntry {
    /// One of the supported outbound notification events.
    pub event: String,
    /// Time of sending or suppression, or queue time while pending, in Unix milliseconds.
    pub at_ms: i64,
    pub outcome: NotificationHistoryOutcome,
    /// The recorded earliest retry for a pending entry, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<NotificationHistoryReference>,
}

/// Delivery state recorded on an individual outbox entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationHistoryOutcome {
    Pending,
    Sent,
    Suppressed,
}

/// A validated reference to the card or exact Git object named by the event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NotificationHistoryReference {
    Card { card: crate::Wide },
    Commit { sha: String },
}

/// Read-only routing projection for a hypothetical event, in channel name order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationRoutingPreview {
    pub identity: String,
    pub repo: String,
    pub event: String,
    pub channels: Vec<NotificationRoute>,
}

/// Routing and known delivery conditions of one live channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationRoute {
    pub name: String,
    pub kind: String,
    pub state: NotificationRouteState,
    pub hold: Option<NotificationDeliveryHold>,
}

/// Admission of a new event and presence of the credential used to deliver it.
/// Eligible routes match and have a credential. Routes missing a credential still match.
/// Successful delivery depends on the destination and current delivery conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationRouteState {
    Eligible,
    NotSubscribed,
    RepoOptedOut,
    MissingCredential,
}

/// A locally known reason a routable notice would have to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDeliveryHold {
    Paused,
    PendingMark,
    ServiceBackoff,
    MinimumGap,
}

/// In-memory observations of the identity's Telegram command worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelegramHealth {
    /// Start of the observation window, in Unix milliseconds.
    pub daemon_started_ms: i64,
    pub state: TelegramWorkerState,
    /// Last valid update batch, including an empty batch, in Unix milliseconds.
    pub last_poll_ok_ms: Option<i64>,
    /// Last successful command response, in Unix milliseconds.
    pub last_reply_ok_ms: Option<i64>,
    /// Successful command response attempts (including menu sends and edits).
    pub reply_successes: u64,
    /// Failed command response attempts, including attempts later retried.
    pub reply_failures: u64,
    /// Explicit rate limits observed across polls, replies and callback acknowledgements.
    pub rate_limits: u64,
    /// Most recent failure category in this runtime. Successful calls leave it intact.
    pub last_error: Option<TelegramHealthError>,
}

/// Current lifecycle of the Telegram command worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TelegramWorkerState {
    #[default]
    Disabled,
    Unavailable,
    Starting,
    Backoff,
    Healthy,
}

/// Allowlisted failure categories from local setup, polling or response attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TelegramHealthError {
    Startup,
    ChannelUnavailable,
    Inbox,
    Conflict,
    RateLimited,
    Rejected,
    Unavailable,
}

/// A live channel and its outbox summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelStatus {
    pub name: String,
    pub kind: String,
    pub secret_present: bool,
    pub pending: i64,
    pub sent: i64,
    pub dropped: i64,
    /// Age in milliseconds of the oldest pending notice, if any.
    pub oldest_pending_age_ms: Option<i64>,
    /// Earliest stored retry deadline among pending notices, in Unix milliseconds.
    pub next_retry_at_ms: Option<i64>,
    /// Most recent recorded failure category: `rate_limited`, `transient`, `expired`,
    /// or `terminal`. It can describe a retry on a notice that has since been sent.
    pub last_failure: Option<String>,
}

/// Result of `notify.channel.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelAdded {
    pub identity: String,
    pub channel: ChannelView,
}

/// Result of `notify.channel.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelRemoved {
    pub identity: String,
    pub name: String,
}

/// Result of `notify.channel.test`. A send that failed is a result, not an API error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelTested {
    pub identity: String,
    pub name: String,
    /// The channel's service took the message.
    pub accepted: bool,
    /// Why not, when it did not; never the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Params of `notify.hook`: one hook call of an interactive session, reduced. There is no
/// field for the prompt, the assistant's message or a tool's input.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookParams {
    /// The operator token the daemon wrote at start. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    pub identity: String,
    /// The provider's session id.
    pub session_id: String,
    /// The session's transcript: under the identity's Claude configuration directory.
    pub transcript_path: String,
    /// The session's working directory: inside one of the identity's repositories.
    pub cwd: String,
    /// `prompt` (a person typed a prompt), `waiting` (a person is waited on, for `kind`),
    /// `stopped` (the turn ended) or `started` (the session started, from `source`).
    pub event: String,
    /// What `waiting` waits for: the `notification_type`, or `question`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The session's tasks still in flight at `stopped`.
    #[serde(default)]
    pub background: u32,
    /// How `started` started: `startup`, `resume`, `clear`, `compact` or `fork`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl fmt::Debug for HookParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookParams")
            .field("operator", &"<hidden>")
            .field("identity", &self.identity)
            .field("session_id", &self.session_id)
            .field("transcript_path", &self.transcript_path)
            .field("cwd", &self.cwd)
            .field("event", &self.event)
            .field("kind", &self.kind)
            .field("background", &self.background)
            .field("source", &self.source)
            .finish()
    }
}

/// Result of `notify.hook`: empty, also when the call queued nothing, but for a `started` of a
/// person arriving (`startup` or `resume`) while items of the identity need them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookAnswer {
    /// The identity's Needs-you items not named before in this daemon's lifetime, for the
    /// user (Claude Code's `systemMessage`), never for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_debug_form_hides_the_secret_and_the_token() {
        let params = ChannelAddParams {
            operator: "synthetic-operator-1".to_owned(),
            identity: "a".to_owned(),
            name: "ops".to_owned(),
            kind: "fake".to_owned(),
            params: BTreeMap::new(),
            events: vec!["needs_you".to_owned()],
            min_gap_s: 60,
            secret: Some("synthetic-secret-4f1c9a".to_owned()),
        };
        let shown = format!("{params:?}");
        assert!(!shown.contains("synthetic-secret-4f1c9a"), "{shown}");
        assert!(!shown.contains("synthetic-operator-1"), "{shown}");
    }
}
