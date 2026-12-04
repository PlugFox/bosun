//! The identity's own cards (#300). The identity and card number identify a card, including
//! one in the inbox. The operator token authorizes each write.

use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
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
    /// Issue URL or `owner/repo#number` on the identity's host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default)]
    pub role: CardLinkRole,
}

fn backlog() -> String {
    "Backlog".to_owned()
}

/// The relationship of a card to its linked issue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardLinkRole {
    #[default]
    Refs,
    Closes,
}

/// Params of `card.link`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardLinkParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    /// Issue URL or `owner/repo#number` on the identity's host.
    pub issue: String,
    #[serde(default)]
    pub role: CardLinkRole,
}

/// Params of `card.unlink`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardUnlinkParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
}

/// Params of `card.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSyncParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    /// Omit to read each issue linked to a visible card outside Done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
}

/// A parsed issue URL or short reference. A short reference has no host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueLocator<'a> {
    pub host: Option<&'a str>,
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: u64,
}

impl<'a> IssueLocator<'a> {
    /// Parses the accepted issue reference forms.
    #[must_use]
    pub fn parse(value: &'a str) -> Option<Self> {
        let (host, owner, repo, number) = if let Some(url) = value.strip_prefix("https://") {
            let [host, owner, repo, "issues", number] = url.split('/').collect::<Vec<_>>()[..]
            else {
                return None;
            };
            if !host.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }) {
                return None;
            }
            (Some(host), owner, repo, number)
        } else {
            let (repository, number) = value.split_once('#')?;
            let (owner, repo) = repository.split_once('/')?;
            (None, owner, repo, number)
        };
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if !valid(owner) || !valid(repo) || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number: i32 = number.parse().ok()?;
        Some(Self {
            host,
            owner,
            repo,
            number: u64::try_from(number).ok().filter(|n| *n > 0)?,
        })
    }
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
    /// Scope the reorder to the current column, using the guard's anchor instead of `before`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<CardRankGuard>,
}

/// Reorder relative to a live card in the expected administrative column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardRankGuard {
    pub column: CardRankColumn,
    pub anchor: u64,
    pub position: CardRankPosition,
}

/// Columns that admit guarded reordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CardRankColumn {
    Backlog,
    Ready,
}

/// Placement relative to the anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CardRankPosition {
    Before,
    After,
}

/// Params of `card.place`. Read the card and anchor guards from `card.show` on this identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardPlaceParams {
    pub identity: String,
    #[serde(default)]
    pub operator: String,
    pub card: u64,
    pub source: CardPlaceSource,
    pub source_guard: String,
    pub column: CardRankColumn,
    pub target: CardPlaceTarget,
    /// The scoped Ready preview guard. Browser placements into Ready require it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_preview_guard: Option<String>,
}

/// Params of `card.ready_preview`. Use the same observations for the preview and the place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardReadyPreviewParams {
    pub identity: String,
    pub card: u64,
    pub source: CardPlaceSource,
    pub source_guard: String,
    pub target: CardPlaceTarget,
}

/// Configured admission for one observed placement into Ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardReadyPreview {
    pub card: u64,
    pub title: String,
    pub repo: String,
    pub guard: String,
    pub preset: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub wall_seconds: Option<crate::Wide>,
    pub token_eqv: Option<crate::Wide>,
    pub findings: Vec<LintFinding>,
    pub unresolved_dependencies: Vec<u64>,
    /// Some findings or dependencies fell outside the preview's limits.
    pub reasons_truncated: bool,
}

/// The observed source column, using its board name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CardPlaceSource {
    Backlog,
    Ready,
    #[serde(rename = "Needs you")]
    NeedsYou,
}

/// A position within the destination column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum CardPlaceTarget {
    Before { anchor: u64, guard: String },
    After { anchor: u64, guard: String },
    Top,
    Bottom,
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
    /// When supplied, change only a Done card observed in the opposite archive state.
    /// Use the opaque placement guard returned by `card.show`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
}

/// Params of `card.show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardShowParams {
    pub identity: String,
    pub card: u64,
}

/// Exact card read params for `card.summary` and `card.blocker_chain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSummaryParams {
    pub identity: String,
    pub card: u64,
    /// When supplied, the exact card must belong to this repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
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
    /// Filter by an issue URL or `owner/repo#number` on the identity's host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
}

/// Params of `card.page`. Start without a cursor and continue with the returned cursor
/// and the same filters and limit. An invalid or incompatible cursor returns `INVALID_PARAMS`.
/// A membership or order change anywhere on the identity's board returns `BOARD_PAGE_CHANGED`.
/// Discard earlier pages and start again in this case. Cursors expire on daemon restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardPageParams {
    pub identity: String,
    /// Include the identity's card repository names on the first page, independent of filters.
    #[serde(default)]
    pub include_repositories: bool,
    /// Filter by repository name. Omit for all repositories and the inbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The column's name on the board. Omit to search across all columns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// Select archived cards when true, visible cards otherwise.
    #[serde(default)]
    pub archived: bool,
    /// An exact ID (for example C-12 or 12), or a case-insensitive title substring.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// An exact, case-sensitive card label. Omit to include cards with any labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Rows per page, from 1 to 100. Defaults to 50.
    #[serde(default = "default_card_page_limit")]
    #[schemars(range(min = 1, max = 100))]
    pub limit: u16,
    /// Opaque continuation of the same query. Omit for the first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

const fn default_card_page_limit() -> u16 {
    50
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

/// Result of `card.new`, `card.move` and `card.place`.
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
    /// The linked issue's URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
}

/// A lightweight row from `card.page`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardPageRow {
    #[serde(flatten)]
    pub row: CardListRow,
    /// UTC milliseconds when the card was archived, absent for visible cards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_ms: Option<i64>,
    /// UTC milliseconds of the transition into Done. Null on an active card or when
    /// a Done card has no recorded completion, such as a legacy import.
    pub completed_ms: Option<i64>,
}

/// Result of `card.page`. Active cards come first by rank then ID, ascending. Done
/// follows by completion time then ID, descending. Done cards with unknown times
/// follow dated completions, ordered by descending ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardPage {
    pub rows: Vec<CardPageRow>,
    /// Repository names across visible and archived cards. Only returned when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
    /// Number of cards matching the filters, including those before this page.
    pub total: u64,
    /// Omitted on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Result of `card.list`. The issue filter also returns progress across all its links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CardList {
    Issue {
        cards: Vec<CardListRow>,
        done: usize,
        total: usize,
    },
    /// The original array response, used when there is no issue filter.
    #[serde(untagged)]
    Rows(Vec<CardListRow>),
}

impl JsonSchema for CardList {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("CardList")
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        // `items` applies to the legacy array. The object rules describe the tagged result.
        json_schema!({
            "type": ["array", "object"],
            "description": "Card rows in board order, with progress when filtered by issue.",
            "items": generator.subschema_for::<CardListRow>(),
            "properties": {
                "type": { "const": "issue" },
                "cards": generator.subschema_for::<Vec<CardListRow>>(),
                "done": generator.subschema_for::<usize>(),
                "total": generator.subschema_for::<usize>(),
            },
            "required": ["type", "cards", "done", "total"],
        })
    }
}

impl CardList {
    /// The filtered rows, in board order.
    #[must_use]
    pub fn rows(&self) -> &[CardListRow] {
        match self {
            Self::Rows(cards) | Self::Issue { cards, .. } => cards,
        }
    }
}

#[cfg(test)]
mod list_tests {
    use serde_json::{from_value, json, to_value};

    use super::CardList;

    #[test]
    fn lists_preserve_the_array_and_tag_issue_progress() {
        let filtered = CardList::Issue {
            cards: Vec::new(),
            done: 1,
            total: 2,
        };
        for (list, wire) in [
            (CardList::Rows(Vec::new()), json!([])),
            (
                filtered,
                json!({"type": "issue", "cards": [], "done": 1, "total": 2}),
            ),
        ] {
            assert_eq!(to_value(&list).unwrap(), wire);
            assert_eq!(from_value::<CardList>(wire).unwrap(), list);
        }
    }
}

/// The linked issue's metadata, with provenance counts for the retained comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardLinkDetail {
    pub role: CardLinkRole,
    pub issue: String,
    pub title: String,
    pub state: String,
    pub updated_at: String,
    pub fetched_ms: i64,
    pub body_off_allowlist: bool,
    pub comments_off_allowlist: usize,
    pub comments_cut: i64,
}

/// The outcome of refreshing one linked issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardSyncStatus {
    Unchanged,
    Updated,
    NowClosed,
    Failed,
}

/// One entry in the result of `card.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardIssueSync {
    pub issue: String,
    pub status: CardSyncStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Issue refreshes attempted by `card.sync`, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSync {
    pub issues: Vec<CardIssueSync>,
    pub rate_limited: bool,
}

/// Result of `card.show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardDetail {
    #[serde(flatten)]
    pub row: CardListRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<CardLinkDetail>,
    pub body: String,
    /// `<repo>#<card>`, absent for an inbox card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The item's recorded state, if it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Current attempt and latest verdict, when an item has been recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<CardRunSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_key: Option<String>,
    /// The old `<repo>#<number>` of a card imported with renumbering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<String>,
    pub revision: u64,
    /// Opaque observation of this card for `card.place` and guarded `card.archive`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_guard: Option<String>,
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

/// Compact execution status for a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRunSummary {
    pub attempt: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_you_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verdict: Option<CardVerdictSummary>,
}

/// The most recent verdict for an item across its attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardVerdictSummary {
    pub attempt: u32,
    /// "running" until the verdict has a result.
    pub result: String,
}

/// The maximum number of direct dependencies in a card summary.
pub const CARD_SUMMARY_DEPENDENCY_LIMIT: usize = 10;

/// An exact card's local board status, without full card details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSummary {
    pub card: u64,
    pub repo: Option<String>,
    pub title: String,
    pub column: String,
    /// The latest completed verdict, when a current Ready wait is unavailable or inapplicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verdict: Option<CardVerdictSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_wait: Option<CardReadyWait>,
    /// Direct dependencies in contract order, scoped to the card's board.
    #[schemars(length(max = 10))]
    pub dependencies: Vec<CardSummaryDependency>,
    pub dependencies_truncated: bool,
}

/// A direct dependency. An absent column means the reference did not resolve on this board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSummaryDependency {
    pub card: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// The maximum number of dependency edges followed from the selected card.
pub const CARD_BLOCKER_CHAIN_DEPTH: u8 = 4;
/// The maximum number of displayed dependency references, including terminal references.
pub const CARD_BLOCKER_CHAIN_ROWS: usize = 32;

/// Result of `card.blocker_chain`. Lists follow contract order and omit the selected card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardBlockerChain {
    pub identity: String,
    pub card: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub blockers: Vec<CardBlockerNode>,
    /// More references exist beyond the depth or row limit.
    pub truncated: bool,
}

/// One dependency reference in the selected card's repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardBlockerNode {
    pub card: u64,
    pub status: CardBlockerStatus,
    /// Visible details for cards on this board, including archived cards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<CardBlockerTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revisit: Option<CardBlockerRevisit>,
    /// Dependencies of a first-visited, non-archived local card.
    pub blockers: Vec<CardBlockerNode>,
}

/// How the dependency reference resolved in the selected identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardBlockerStatus {
    Local,
    Archived,
    Missing,
    CrossRepository,
}

/// Why a reference already encountered in the chain was not expanded again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardBlockerRevisit {
    Repeated,
    Cycle,
}

/// Compact details for a dependency on the selected card's board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardBlockerTarget {
    pub title: String,
    pub column: String,
    /// The observed wait at the time of the read, when available for this card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<ReadyWaitReason>,
}

/// A Ready card's observed wait, or the status of the observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardReadyWait {
    pub reason: ReadyWaitReason,
    /// Remaining lifetime at the time of the read, for poll-based observations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_for_ms: Option<u64>,
}

/// Safe Ready status labels shared with the Progress read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReadyWaitReason {
    ManualPause,
    Hold,
    Active,
    Slot,
    Dependencies,
    NextTick,
    NoCandidate,
    Stale,
    Unavailable,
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
