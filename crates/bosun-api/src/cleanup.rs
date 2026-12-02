//! The read-only inventory of one identity's workspace leftovers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `cleanup.inventory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupParams {
    pub identity: String,
    /// A configured repository name. With no name, inspect this identity's repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// Result of `cleanup.inventory`, ordered by repository and path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupInventory {
    pub identity: String,
    pub entries: Vec<CleanupEntry>,
}

/// One observed path and the inventory's assessment at the time of the read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupEntry {
    pub repo: String,
    pub path: String,
    pub kind: CleanupKind,
    /// Time since the recorded end or creation, or since the last modification when unrecorded.
    pub age_ms: Option<u64>,
    /// The last size recorded by Bosun, when known.
    pub bytes: Option<u64>,
    pub protected: bool,
    pub reason: CleanupReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    Worktree,
    VerdictCheckout,
    QuarantinedDirectory,
    GitAdmin,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupReason {
    CleanMerged,
    StaleAdmin,
    EmptyQuarantine,
    Active,
    Retained,
    Leased,
    Dirty,
    Unmerged,
    OutsideRoot,
    Unresolved,
}

impl CleanupReason {
    /// Whether the inventory found a reason to protect the path.
    #[must_use]
    pub fn protected(self) -> bool {
        !matches!(
            self,
            Self::CleanMerged | Self::StaleAdmin | Self::EmptyQuarantine
        )
    }
}
