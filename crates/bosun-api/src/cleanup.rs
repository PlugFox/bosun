//! Preview and selective cleanup of one identity's workspace leftovers.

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
    /// Whether this daemon supports applying eligible cleanup candidates.
    #[serde(default)]
    pub apply_supported: bool,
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
    /// Selects this exact observation for `cleanup.apply`, when supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
}

/// Params of `cleanup.apply`. A missing confirmation defaults to refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanupApplyParams {
    pub identity: String,
    pub repo: String,
    pub candidate_id: String,
    #[serde(default)]
    pub confirm: bool,
}

/// The outcome for the one selected artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CleanupApplyOutcome {
    Removed {
        /// Whether the ledger also recorded the completed removal.
        recorded: bool,
    },
    Refused {
        reason: CleanupRefusal,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CleanupRefusal {
    ConfirmationRequired,
    CandidateChanged,
    Protected { reason: CleanupReason },
    UnsupportedPlatform,
    Unavailable,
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
