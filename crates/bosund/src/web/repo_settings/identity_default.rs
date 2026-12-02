//! The served identity's catalog and the one editable default selection.

use std::sync::Arc;

use bosun_api::{
    IdentityModelDefaultApplied, IdentityModelDefaultEditParams, IdentityModelDefaultPreview,
    IdentityModelDefaultView, RepoSetting, method,
};
use bosun_config::{Config, Identity};

use super::{
    ErrorObject, Prepared, SettingsFile, State, Value, api, blocking, catalog, changed, code,
    config_watch, digest, edit, preset_setting, reload, unavailable,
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
        let configured = disk
            .as_ref()
            .and_then(|config| config.identities.get(&name))
            .and_then(|identity| identity.default_preset.clone());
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
            configured,
            effective: effective_default(identity, &name),
            presets,
            identity: name,
        })
    }

    fn prepare_identity_default(
        &self,
        request: IdentityModelDefaultEditParams,
    ) -> Result<Prepared, ErrorObject> {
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
        self.prepare_edit(original, before, |doc| {
            edit::patch_identity_default(doc, name, request.default_preset);
            Ok(())
        })
    }

    fn preview_identity_default(
        &self,
        request: IdentityModelDefaultEditParams,
    ) -> Result<IdentityModelDefaultPreview, ErrorObject> {
        let name = request.identity.clone();
        let revision = request.revision.clone();
        let prepared = self.prepare_identity_default(request)?;
        let identity = identity(&prepared.config, &name)?;
        Ok(IdentityModelDefaultPreview {
            revision,
            restart_pending: self.identity_restart_pending(&prepared.config, &name),
            configured: identity.default_preset.clone(),
            effective: effective_default(identity, &name),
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
            let prepared = file.prepare_identity_default(request)?;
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

fn effective_default(identity: &Identity, name: &str) -> RepoSetting<Option<String>> {
    preset_setting(identity.model_default(name))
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
        state.identity(&p.identity)?;
        let file = file.clone();
        blocking(move || file.preview_identity_default(p)).await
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
