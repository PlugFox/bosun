//! The served identity's catalog and the one editable default selection.

use std::collections::BTreeMap;
use std::sync::Arc;

use bosun_api::{
    IdentityModelDefaultApplied, IdentityModelDefaultEditParams, IdentityModelDefaultPreview,
    IdentityModelDefaultView, RepoSetting, RepoSettingsCandidate, RepoSettingsEffective, method,
};
use bosun_config::{Config, Identity};

use super::{
    ErrorObject, Prepared, RepoSet, SettingsFile, State, Value, api, blocking, candidate, catalog,
    changed, code, config_watch, digest, edit, effective, preset_setting, reload, unavailable,
};

impl SettingsFile {
    fn identity_revision(&self, name: &str, stamp: [u8; 32]) -> String {
        self.scoped_revision(&["bosun identity model default", name], stamp)
    }

    fn identity_restart_pending(&self, config: &Config, name: &str) -> bool {
        config_watch::identity_restart_pending(&self.baseline.get(), config, name)
    }

    fn get_identity_default(&self, name: String) -> Result<IdentityModelDefaultView, ErrorObject> {
        let (active, observed) = self.current();
        let identity = identity(&active, &name)?;
        let bytes = edit::read(&self.path).map_err(|_| unavailable())?;
        let stamp = digest(&bytes);
        let disk = self.parsed(&bytes).ok();
        let disk_identity = disk
            .as_ref()
            .and_then(|config| config.identities.get(&name));
        let fallbacks = identity
            .presets
            .keys()
            .map(|label| (label.clone(), fallback_candidates(identity, label)))
            .collect();
        let mut presets: Vec<_> = catalog(identity).collect();
        // Mutant (`mutant_follow_identity_default_leaks_other_scope`): the catalog includes
        // choices from another served identity.
        if bosun_mutant::mutant!("mutant_follow_identity_default_leaks_other_scope") {
            for (other, identity) in &active.identities {
                if other != &name {
                    presets.extend(catalog(identity));
                }
            }
        }
        Ok(IdentityModelDefaultView {
            revision: self.identity_revision(&name, stamp),
            reload: reload(observed, stamp),
            restart_pending: self.identity_restart_pending(disk.as_ref().unwrap_or(&active), &name),
            configured: disk_identity.and_then(|identity| identity.default_preset.clone()),
            config_valid: disk_identity.is_some(),
            effective: effective_default(identity, &name),
            presets,
            fallbacks,
            identity: name,
        })
    }

    fn check_identity_default_edit(
        &self,
        request: &IdentityModelDefaultEditParams,
    ) -> Result<(Vec<u8>, Config), ErrorObject> {
        let name = &request.identity;
        identity(&self.current().0, name)?;
        let original = edit::read(&self.path).map_err(|_| unavailable())?;
        // Mutant (`mutant_follow_identity_default_ignores_revision`): stale confirmations
        // can update the latest file.
        if !bosun_mutant::mutant!("mutant_follow_identity_default_ignores_revision")
            && self.identity_revision(name, digest(&original)) != request.revision
        {
            return Err(changed());
        }
        let before = self.parsed(&original)?;
        identity(&before, name)?;
        Ok((original, before))
    }

    fn prepare_identity_default(
        &self,
        request: IdentityModelDefaultEditParams,
        original: Vec<u8>,
        before: Config,
    ) -> Result<Prepared, ErrorObject> {
        self.prepare_edit(original, before, |doc| {
            edit::patch_identity_default(doc, &request.identity, request.default_preset);
            Ok(())
        })
    }

    fn preview_identity_default(
        &self,
        request: IdentityModelDefaultEditParams,
        admitted: &RepoSet,
    ) -> Result<IdentityModelDefaultPreview, ErrorObject> {
        let name = request.identity.clone();
        let revision = request.revision.clone();
        let (original, before) = self.check_identity_default_edit(&request)?;
        let repos = admitted.snapshot();
        let before_claims = repo_claims(&before, &name, repos.boards.keys())?;
        let prepared = self.prepare_identity_default(request, original, before)?;
        let after_claims = repo_claims(&prepared.config, &name, repos.boards.keys())?;
        let affected_repositories = before_claims
            .into_iter()
            .filter_map(|(name, before)| {
                claim_changed(&before, &after_claims[&name]).then_some(name)
            })
            .collect();
        let identity = identity(&prepared.config, &name)?;
        let effective = effective_default(identity, &name);
        let candidate = effective
            .value
            .as_deref()
            .map(|label| candidate(label, &identity.presets[label]));
        let fallbacks = effective
            .value
            .as_deref()
            .map_or_else(Vec::new, |label| fallback_candidates(identity, label));
        Ok(IdentityModelDefaultPreview {
            revision,
            affected_repositories,
            restart_pending: self.identity_restart_pending(&prepared.config, &name),
            configured: identity.default_preset.clone(),
            effective,
            candidate,
            fallbacks,
            identity: name,
        })
    }

    async fn apply_identity_default(
        self: Arc<Self>,
        request: IdentityModelDefaultEditParams,
    ) -> Result<IdentityModelDefaultApplied, ErrorObject> {
        let file = self.clone();
        let name = request.identity.clone();
        let target = name.clone();
        let (stamp, restart_pending) = blocking(move || {
            let _guard = file.edits.lock().map_err(|_| unavailable())?;
            let (original, before) = file.check_identity_default_edit(&request)?;
            let prepared = file.prepare_identity_default(request, original, before)?;
            let stamp = file.persist(&prepared)?;
            Ok((
                stamp,
                file.identity_restart_pending(&prepared.config, &target),
            ))
        })
        .await?;
        Ok(IdentityModelDefaultApplied {
            revision: self.identity_revision(&name, stamp),
            reload: self.await_reload(stamp).await?,
            restart_pending,
            identity: name,
        })
    }
}

fn identity<'a>(config: &'a Config, name: &str) -> Result<&'a Identity, ErrorObject> {
    config
        .identities
        .get(name)
        .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, ""))
}

pub(super) fn effective_default(identity: &Identity, name: &str) -> RepoSetting<Option<String>> {
    preset_setting(identity.model_default(name))
}

fn fallback_candidates(identity: &Identity, label: &str) -> Vec<RepoSettingsCandidate> {
    identity.presets[label]
        .fallback
        .iter()
        .map(|label| candidate(label, &identity.presets[label]))
        .collect()
}

fn repo_claims<'a>(
    config: &Config,
    name: &str,
    admitted: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<String, RepoSettingsEffective>, ErrorObject> {
    let identity = identity(config, name)?;
    Ok(admitted
        .filter_map(|repo_name| {
            let repo = config
                .repos
                .get(repo_name)
                .filter(|repo| repo.identity == name)?;
            Some((
                repo_name.clone(),
                effective(repo_name, repo, identity, config),
            ))
        })
        .collect())
}

fn claim_changed(before: &RepoSettingsEffective, after: &RepoSettingsEffective) -> bool {
    // Switching from legacy medium to explicit medium can change the source alone.
    before.preset.value != after.preset.value
        || before.provider.value != after.provider.value
        || before.model.value != after.model.value
        || before.effort.value != after.effort.value
        || before.fallback.value != after.fallback.value
}

pub(crate) async fn get(
    state: &State,
    file: Option<&Arc<SettingsFile>>,
    params: Value,
) -> Result<Value, ErrorObject> {
    let file = file.ok_or_else(unavailable)?;
    api::call::<method::IdentityModelDefaultGet, _, _>(params, |p| async move {
        state.identity(&p.identity)?;
        let file = file.clone();
        blocking(move || file.get_identity_default(p.identity)).await
    })
    .await
}

pub(in crate::web) async fn preview(
    state: &State,
    file: Option<&Arc<SettingsFile>>,
    params: Value,
) -> Result<Value, ErrorObject> {
    let file = file.ok_or_else(unavailable)?;
    api::call::<method::IdentityModelDefaultPreview, _, _>(params, |p| async move {
        let admitted = state.identity(&p.identity)?.repos.clone();
        let file = file.clone();
        blocking(move || file.preview_identity_default(p, &admitted)).await
    })
    .await
}

pub(crate) async fn apply(
    state: &State,
    file: Option<&Arc<SettingsFile>>,
    params: Value,
) -> Result<Value, ErrorObject> {
    let file = file.ok_or_else(unavailable)?;
    api::call::<method::IdentityModelDefaultApply, _, _>(params, |p| async move {
        state.identity(&p.identity)?;
        file.clone().apply_identity_default(p).await
    })
    .await
}
