//! The dashboard's identity preset catalog and guarded default selection.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{RepoSetting, RepoSettingEdit, RepoSettingsCandidate, RepoSettingsReload};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdentityModelDefaultParams {
    pub identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdentityModelDefaultEditParams {
    pub identity: String,
    /// Opaque revision obtained by reading this identity's catalog.
    pub revision: String,
    pub default_preset: RepoSettingEdit<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdentityModelDefaultView {
    pub identity: String,
    pub revision: String,
    pub presets: Vec<RepoSettingsCandidate>,
    /// The active catalog's directly configured fallback candidates, in order.
    pub fallbacks: BTreeMap<String, Vec<RepoSettingsCandidate>>,
    /// Whether the file is valid and still contains this identity.
    pub config_valid: bool,
    /// The explicit selection on disk, when the file is valid and the key is set.
    pub configured: Option<String>,
    /// The baseline preset for an inheriting repository and where it came from.
    pub effective: RepoSetting<Option<String>>,
    pub reload: RepoSettingsReload,
    pub restart_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdentityModelDefaultPreview {
    pub identity: String,
    /// Send this base revision and the same selection to apply.
    pub revision: String,
    pub configured: Option<String>,
    pub effective: RepoSetting<Option<String>>,
    pub candidate: Option<RepoSettingsCandidate>,
    pub fallbacks: Vec<RepoSettingsCandidate>,
    /// Served repositories whose default claim values change relative to the file being edited.
    pub affected_repositories: Vec<String>,
    pub restart_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdentityModelDefaultApplied {
    pub identity: String,
    pub revision: String,
    pub reload: RepoSettingsReload,
    pub restart_pending: bool,
}
