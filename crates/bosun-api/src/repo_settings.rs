//! The dashboard's typed repository defaults and changes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Wide;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoSettingsParams {
    pub identity: String,
    pub repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoSettingsEditParams {
    pub identity: String,
    pub repo: String,
    /// Opaque revision from `repo.settings.get`, for this identity and repository.
    pub revision: String,
    pub edits: RepoSettingsEdits,
}

/// Only supplied edits are applied. `inherit` removes the repository's key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoSettingsEdits {
    pub preset: Option<RepoSettingEdit<String>>,
    pub model: Option<RepoSettingEdit<String>>,
    pub effort: Option<RepoSettingEdit<String>>,
    pub fallback: Option<RepoSettingEdit<Vec<String>>>,
    pub priority: Option<RepoSettingEdit<u32>>,
    pub budget_eqv: Option<RepoSettingEdit<Wide>>,
    pub budget_wall_s: Option<RepoSettingEdit<Wide>>,
    pub verdict_timeout_s: Option<RepoSettingEdit<Wide>>,
    pub auto_pause: Option<RepoSettingEdit<bool>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RepoSettingEdit<T> {
    Set { value: T },
    Inherit {},
}

/// Repository keys explicitly present in the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsConfigured {
    pub preset: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fallback: Option<Vec<String>>,
    pub priority: Option<u32>,
    pub budget_eqv: Option<Wide>,
    pub budget_wall_s: Option<Wide>,
    pub verdict_timeout_s: Option<Wide>,
    pub auto_pause: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSetting<T> {
    pub value: T,
    /// The key or default that supplied the value.
    pub source: String,
}

/// The claim defaults for a card without preset labels or contract overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsEffective {
    pub preset: RepoSetting<Option<String>>,
    pub provider: RepoSetting<String>,
    pub model: RepoSetting<Option<String>>,
    pub effort: RepoSetting<Option<String>>,
    pub fallback: RepoSetting<Vec<RepoSettingsCandidate>>,
    pub priority: RepoSetting<u32>,
    pub budget_eqv: RepoSetting<Option<Wide>>,
    pub budget_wall_s: RepoSetting<Option<Wide>>,
    pub verdict_timeout_s: RepoSetting<Wide>,
    pub auto_pause: RepoSetting<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsCandidate {
    pub preset: String,
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RepoSettingsReload {
    /// The watcher accepted these bytes. Restart-only state is reported separately.
    Effective,
    /// The watcher has yet to confirm this revision.
    Pending,
    /// The watcher kept its previous configuration.
    Refused,
    /// The saved revision was replaced before apply confirmed it.
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RepoSettingsLanding {
    Local,
    Merge,
    Pr,
}

/// Read-only post-batch settings observed on disk and in the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsPostBatch {
    /// Absent while the file fails validation.
    pub configured: Option<bool>,
    pub configured_timeout_s: Option<Wide>,
    /// The active configuration enables the recipe on a served queue.
    pub active: bool,
    pub active_timeout_s: Option<Wide>,
    /// Unix milliseconds of the watcher's latest accepted settings, if observed.
    pub last_successful_reload_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsView {
    pub identity: String,
    pub repo: String,
    pub revision: String,
    pub reload: RepoSettingsReload,
    /// Restart-only changes in this repository's binding or identity.
    pub restart_pending: bool,
    /// Absent while the file fails validation.
    pub configured: Option<RepoSettingsConfigured>,
    pub effective: RepoSettingsEffective,
    /// The active identity preset that a repository without local model policy would use.
    pub identity_default: RepoSetting<Option<String>>,
    pub presets: Vec<RepoSettingsCandidate>,
    pub landing: RepoSettingsLanding,
    pub worktree_enabled: bool,
    pub notification_channels_configured: bool,
    pub post_batch: RepoSettingsPostBatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsPreview {
    pub identity: String,
    pub repo: String,
    /// Revision the preview was based on. Send it with the same edits to apply.
    pub revision: String,
    pub restart_pending: bool,
    pub configured: RepoSettingsConfigured,
    pub effective: RepoSettingsEffective,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoSettingsApplied {
    pub identity: String,
    pub repo: String,
    /// The revision saved by this call.
    pub revision: String,
    pub reload: RepoSettingsReload,
    pub restart_pending: bool,
}
