//! The identity's own cards (#300). The identity and card number identify a card, including
//! one in the inbox. The operator token authorizes each write.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::LintFinding;

/// Params of `card.new`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardNewParams {
    pub identity: String,
    /// The operator token. Missing, it is refused like a wrong one.
    #[serde(default)]
    pub operator: String,
    /// A configured repository of this identity. Omit it to create an inbox card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub labels: Vec<String>,
    /// `Backlog` (default) or `Ready`. An inbox card can only be in Backlog.
    #[serde(default = "backlog")]
    pub column: String,
}

fn backlog() -> String {
    "Backlog".to_owned()
}

/// Params of `card.edit`. Each supplied field replaces its old value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardEditParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// A configured repository of this identity. Assignment can change only in Backlog.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// Params of `card.move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardMoveParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    /// `Backlog`, `Ready` or `Done`, by its name on the board.
    pub column: String,
}

/// Params of `card.rank`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRankParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    /// Place the card directly above this card, or at the bottom when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
}

/// Params of `card.comment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardCommentParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    pub body: String,
}

/// Params of `card.close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardCloseParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    pub closed: bool,
}

/// Params of `card.archive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardArchiveParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    pub archived: bool,
}

/// Params of `card.show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardShowParams {
    pub identity: String,
    pub card: u64,
}

/// Params of `card.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardListParams {
    pub identity: String,
    /// Filter by repository name. Omit it for all repositories and the inbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Filter by the column's name on the board. Omit it for every column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// List archived cards when true, visible cards otherwise.
    #[serde(default)]
    pub archived: bool,
}

/// Params of `card.migrate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardMigrateParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub repo: String,
    /// An absolute TOML board path. Omit it to read the repository's served board.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    /// Allocate fresh ids in source board order.
    #[serde(default)]
    pub renumber: bool,
}

/// Result of `card.migrate`. A dry run reports the same counts as a copy would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardMigration {
    /// Newly copied cards by column name, excluding replays.
    pub columns: BTreeMap<String, usize>,
    pub skipped: usize,
    pub dropped_claim_markers: usize,
    /// Highest source number, including replays. Absent for an empty source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest_id: Option<u64>,
    /// Unnumbered drafts that stay on the old board, when the backend reports them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drafts_left_behind: Option<usize>,
    /// Source number to destination id, including cards found by key on a replay.
    /// Empty in a dry run because it allocates no ids.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub renumbered: BTreeMap<u64, u64>,
    /// Blockers outside the copied board, grouped by source card number.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dangling_blocked_by: BTreeMap<u64, Vec<u64>>,
    /// Source numbers whose fenced contract could not be parsed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unparsed_contracts: Vec<u64>,
}

/// Params of `card.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardExportParams {
    pub identity: String,
    /// Filter by repository name. Omit it for every repository and the inbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Include archived cards as well as visible cards. Defaults to true.
    #[serde(default = "include_archived")]
    pub archived: bool,
}

fn include_archived() -> bool {
    true
}

/// One Markdown backup file, with the card's metadata in TOML front matter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardBackupFile {
    pub name: String,
    pub text: String,
}

/// Result of `card.export`, with one file per card in id order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardExport {
    pub files: Vec<CardBackupFile>,
}

/// Params of `card.restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRestoreParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub files: Vec<CardBackupFile>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Result of `card.restore`. A dry run reports the cards it would restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRestore {
    pub cards: usize,
    pub dry_run: bool,
    /// Repository names in the backup that are absent from this identity's configuration.
    pub unconfigured_repos: Vec<String>,
}

/// Result of `card.new` and `card.move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardPlacement {
    pub card: u64,
    /// `<repo>#<card>`, absent for an inbox card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Warnings from lint on entry to Ready. On failure the RPC error data is the list of
    /// findings, including errors.
    pub warnings: Vec<LintFinding>,
}

/// Result of `card.edit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardEdited {
    pub card: u64,
    /// The card is in flight and the loop will use the edit at its next claim.
    pub edit_pending: bool,
}

/// Result of `card.rank`, `card.comment`, `card.close` and `card.archive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardChanged {
    pub card: u64,
}

/// One row of `card.list`. Results are ordered by column, then rank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardListRow {
    pub card: u64,
    /// Absent for an inbox card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub title: String,
    pub column: String,
    pub labels: Vec<String>,
    pub rank: i64,
}

/// Result of `card.show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardDetail {
    #[serde(flatten)]
    pub row: CardListRow,
    pub body: String,
    /// `<repo>#<card>`, absent for an inbox card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The item's recorded state, if it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_key: Option<String>,
    /// The old `<repo>#<number>` of a card imported with renumbering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<String>,
    pub revision: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_ms: Option<i64>,
    /// Unkeyed comments, oldest first.
    pub journal: Vec<CardJournalEntry>,
    /// Keyed comments written by the daemon.
    pub daemon_comments: Vec<CardDaemonComment>,
    /// Changes to the card, oldest first.
    pub history: Vec<CardHistoryEntry>,
    /// The card numbers named by the contract's `blocked-by`. Empty on a parse error.
    pub blocked_by: Vec<u64>,
}

/// One entry in the card's journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardJournalEntry {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// A keyed comment such as the sticky report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardDaemonComment {
    pub key: String,
    pub body: String,
}

/// One entry in the card's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardHistoryEntry {
    pub id: u64,
    pub kind: String,
    pub actor: String,
    pub detail_json: String,
    pub at_ms: i64,
}
