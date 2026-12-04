//! Identity-scoped repository defaults backed by the daemon's watched configuration file.

mod edit;
pub(super) mod identity_default;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bosun_api::{
    Method as _, RepoSetting, RepoSettingsApplied, RepoSettingsCandidate, RepoSettingsConfigured,
    RepoSettingsEditParams, RepoSettingsEffective, RepoSettingsLanding, RepoSettingsPostBatch,
    RepoSettingsPreview, RepoSettingsReload, RepoSettingsView, Wide, method,
};
use bosun_config::{
    CardKeys, Config, DiskProbe, Identity, LandingMode, Place, Repo, Setting, Source,
};
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use tokio::sync::watch;
use toml_edit::DocumentMut;

use crate::config_watch::{self, Baseline, Observation, Reported};
use crate::repo_set::RepoSet;
use crate::state::Served;

use super::{ErrorObject, State, Value, api, code, digest};

pub(crate) struct SettingsFile {
    path: PathBuf,
    live: watch::Receiver<Arc<Config>>,
    reported: Reported,
    baseline: Baseline,
    probe: Arc<dyn DiskProbe + Send + Sync>,
    key: [u8; 32],
    edits: Mutex<()>,
}

impl SettingsFile {
    pub(crate) fn new(
        path: PathBuf,
        live: watch::Receiver<Arc<Config>>,
        reported: Reported,
        baseline: Baseline,
        probe: Arc<dyn DiskProbe + Send + Sync>,
        operator_token: &str,
    ) -> Self {
        Self {
            path,
            live,
            reported,
            baseline,
            probe,
            key: digest(operator_token.as_bytes()),
            edits: Mutex::new(()),
        }
    }

    fn current(&self) -> (Arc<Config>, Option<Observation>) {
        let reports = self.reported.subscribe();
        let outcome = reports.borrow();
        (self.live.borrow().clone(), outcome.observation)
    }

    /// Observe disk edits even while they are waiting for the live settings watcher.
    pub(super) async fn ready_preview_revision(self: &Arc<Self>) -> Result<String, ErrorObject> {
        let file = self.clone();
        blocking(move || {
            let bytes = edit::read(&file.path).map_err(|_| unavailable())?;
            Ok(file.scoped_revision(&["bosun Ready preview"], digest(&bytes)))
        })
        .await
    }

    fn parsed(&self, bytes: &[u8]) -> Result<Config, ErrorObject> {
        let text = std::str::from_utf8(bytes).map_err(|_| config_invalid())?;
        bosun_config::parse(text, self.probe.as_ref()).map_err(|_| config_invalid())
    }

    fn revision(&self, scope: &Scope, stamp: [u8; 32]) -> String {
        self.scoped_revision(
            &["bosun repo settings", &scope.identity, &scope.name],
            stamp,
        )
    }

    fn scoped_revision(&self, scope: &[&str], stamp: [u8; 32]) -> String {
        // A revision covers the entire file, including intervening edits elsewhere. An HMAC
        // keeps it from being used to verify guesses about credentials in that file.
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("a valid HMAC key");
        for part in scope {
            mac.update(part.as_bytes());
            mac.update(b"\0");
        }
        mac.update(&stamp);
        mac.finalize()
            .into_bytes()
            .iter()
            .fold(String::with_capacity(64), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
    }

    fn restart_pending(&self, scope: &Scope, config: &Config) -> bool {
        config_watch::repo_restart_pending(&self.baseline.get(), config, &scope.name)
    }

    fn get(&self, scope: Scope) -> Result<RepoSettingsView, ErrorObject> {
        let (active, observed) = self.current();
        let (repo, identity) = scope.repo(&active)?;
        let bytes = edit::read(&self.path).map_err(|_| unavailable())?;
        let stamp = digest(&bytes);
        let disk = self.parsed(&bytes).ok();
        let disk_repo = disk
            .as_ref()
            .map(|disk| scope.repo(disk).map(|(repo, _)| repo))
            .transpose()?;
        let disk_recipe = disk_repo.and_then(|repo| repo.post_batch.as_ref());
        let active_recipe = crate::executor::batch_recipe(repo).filter(|_| {
            scope
                .admitted
                .snapshot()
                .boards
                .get(&scope.name)
                .is_some_and(Result::is_ok)
        });
        let post_batch = RepoSettingsPostBatch {
            configured: disk_repo.map(|repo| repo.post_batch.is_some()),
            configured_timeout_s: disk_recipe.map(|recipe| Wide(recipe.timeout.as_secs())),
            active: active_recipe.is_some(),
            active_timeout_s: active_recipe.map(|recipe| Wide(recipe.timeout.as_secs())),
            last_successful_reload_ms: observed.and_then(|now| now.last_successful_reload_ms),
        };
        let reload = reload(observed, stamp);
        // Mutant (`mutant_more_batch_settings_claims_failed_reload_active`): rejected bytes are active.
        let reload =
            if bosun_mutant::mutant!("mutant_more_batch_settings_claims_failed_reload_active")
                && reload == RepoSettingsReload::Refused
            {
                RepoSettingsReload::Effective
            } else {
                reload
            };
        let landing = match repo.landing.mode {
            LandingMode::Local => RepoSettingsLanding::Local,
            LandingMode::Merge => RepoSettingsLanding::Merge,
            LandingMode::Pr => RepoSettingsLanding::Pr,
            _ => return Err(unavailable()),
        };
        Ok(RepoSettingsView {
            revision: self.revision(&scope, stamp),
            reload,
            restart_pending: self.restart_pending(&scope, disk.as_ref().unwrap_or(&active)),
            configured: disk_repo.map(configured),
            effective: effective(&scope.name, repo, identity, &active),
            identity_default: identity_default::effective_default(identity, &repo.identity),
            presets: catalog(identity).collect(),
            landing,
            worktree_enabled: repo.worktree.is_some(),
            notification_channels_configured: false,
            post_batch,
            identity: scope.identity,
            repo: scope.name,
        })
    }

    fn prepare(
        &self,
        scope: &Scope,
        request: RepoSettingsEditParams,
    ) -> Result<Prepared, ErrorObject> {
        scope.repo(&self.current().0)?;
        let original = edit::read(&self.path).map_err(|_| unavailable())?;
        // Mutant (`mutant_run_repo_settings_ignores_revision`): a stale request edits the latest file.
        if !bosun_mutant::mutant!("mutant_run_repo_settings_ignores_revision")
            && self.revision(scope, digest(&original)) != request.revision
        {
            return Err(changed());
        }
        let before = self.parsed(&original)?;
        scope.repo(&before)?;
        self.prepare_edit(original, before, |doc| {
            edit::patch(doc, &scope.name, request.edits)
        })
    }

    fn prepare_edit(
        &self,
        original: Vec<u8>,
        before: Config,
        patch: impl FnOnce(&mut DocumentMut) -> Result<(), ErrorObject>,
    ) -> Result<Prepared, ErrorObject> {
        let mut doc: DocumentMut = std::str::from_utf8(&original)
            .map_err(|_| config_invalid())?
            .parse()
            .map_err(|_| config_invalid())?;
        let rendered_before = doc.to_string();
        patch(&mut doc)?;
        let rendered = doc.to_string();
        let (next, config) = if rendered == rendered_before {
            (None, before)
        } else {
            let config = self.parsed(rendered.as_bytes()).map_err(|_| invalid())?;
            (Some(rendered.into_bytes()), config)
        };
        Ok(Prepared {
            original,
            next,
            config,
        })
    }

    fn preview(
        &self,
        scope: Scope,
        request: RepoSettingsEditParams,
    ) -> Result<RepoSettingsPreview, ErrorObject> {
        let revision = request.revision.clone();
        let prepared = self.prepare(&scope, request)?;
        let (repo, identity) = scope.repo(&prepared.config)?;
        Ok(RepoSettingsPreview {
            revision,
            restart_pending: self.restart_pending(&scope, &prepared.config),
            configured: configured(repo),
            effective: effective(&scope.name, repo, identity, &prepared.config),
            identity: scope.identity,
            repo: scope.name,
        })
    }

    fn save(
        &self,
        scope: &Scope,
        request: RepoSettingsEditParams,
    ) -> Result<([u8; 32], bool), ErrorObject> {
        // Hold the lock from the revision check through replacement, including after a client
        // disconnects from its blocking task. The watcher remains the sole runtime publisher.
        let _guard = self.edits.lock().map_err(|_| unavailable())?;
        let prepared = self.prepare(scope, request)?;
        let stamp = self.persist(&prepared)?;
        Ok((stamp, self.restart_pending(scope, &prepared.config)))
    }

    fn persist(&self, prepared: &Prepared) -> Result<[u8; 32], ErrorObject> {
        let temp = prepared
            .next
            .as_deref()
            .map(|next| edit::stage(&self.path, next))
            .transpose()
            .map_err(|_| unavailable())?;
        edit::persist(temp, &self.path, &prepared.original)?;
        Ok(digest(
            prepared.next.as_deref().unwrap_or(&prepared.original),
        ))
    }

    async fn apply(
        self: Arc<Self>,
        scope: Scope,
        request: RepoSettingsEditParams,
    ) -> Result<RepoSettingsApplied, ErrorObject> {
        let file = self.clone();
        let target = scope.clone();
        let (stamp, restart_pending) = blocking(move || file.save(&target, request)).await?;
        let reload = self.await_reload(stamp).await?;
        Ok(RepoSettingsApplied {
            revision: self.revision(&scope, stamp),
            reload,
            restart_pending,
            identity: scope.identity,
            repo: scope.name,
        })
    }

    async fn await_reload(
        self: &Arc<Self>,
        stamp: [u8; 32],
    ) -> Result<RepoSettingsReload, ErrorObject> {
        let mut observed = self.reported.subscribe();
        let _ = tokio::time::timeout(
            3 * config_watch::INTERVAL,
            observed.wait_for(|seen| {
                seen.observation
                    .is_some_and(|observation| observation.digest == stamp)
            }),
        )
        .await;
        let file = self.clone();
        blocking(move || {
            Ok(match edit::read(&file.path) {
                Ok(bytes) if digest(&bytes) == stamp => reload(file.current().1, stamp),
                Ok(_) => RepoSettingsReload::Superseded,
                Err(_) => RepoSettingsReload::Pending,
            })
        })
        .await
    }
}

struct Prepared {
    original: Vec<u8>,
    next: Option<Vec<u8>>,
    config: Config,
}

#[derive(Clone)]
struct Scope {
    identity: String,
    name: String,
    admitted: RepoSet,
}

impl Scope {
    fn new(served: &Served, name: String) -> Self {
        Self {
            identity: served.name.clone(),
            name,
            admitted: served.repos.clone(),
        }
    }

    fn repo<'a>(&self, config: &'a Config) -> Result<(&'a Repo, &'a Identity), ErrorObject> {
        crate::executor::lookup(config, &self.name)
            .filter(|(repo, _)| {
                // Mutant (`mutant_run_repo_settings_accepts_wrong_identity`): any existing repo is admitted.
                bosun_mutant::mutant!("mutant_run_repo_settings_accepts_wrong_identity")
                    || (repo.identity == self.identity
                        && self.admitted.snapshot().boards.contains_key(&self.name))
            })
            .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, ""))
    }
}

pub(crate) async fn read(
    state: &State,
    file: Option<&Arc<SettingsFile>>,
    name: &str,
    params: Value,
) -> Result<Value, ErrorObject> {
    let file = file.ok_or_else(unavailable)?;
    match name {
        method::RepoSettingsGet::NAME => {
            api::call::<method::RepoSettingsGet, _, _>(params, |p| async move {
                let served = state.identity(&p.identity)?;
                let scope = Scope::new(served, p.repo);
                let file = file.clone();
                let mut view = blocking(move || file.get(scope)).await?;
                view.notification_channels_configured = !served
                    .store
                    .reader()
                    .channels()
                    .await
                    .map_err(|_| unavailable())?
                    .is_empty();
                Ok(view)
            })
            .await
            .map(|mut view| {
                // Mutant (`mutant_run_repo_settings_exposes_private_fields`): the configured path is returned too.
                if bosun_mutant::mutant!("mutant_run_repo_settings_exposes_private_fields") {
                    view["config_path"] = Value::String(file.path.display().to_string());
                }
                // Mutant (`mutant_more_batch_settings_returns_command`): expose recipe text.
                if bosun_mutant::mutant!("mutant_more_batch_settings_returns_command")
                    && let Some(repo) = view["repo"].as_str()
                    && let Some(recipe) = file
                        .current()
                        .0
                        .repos
                        .get(repo)
                        .and_then(|repo| repo.post_batch.as_ref())
                {
                    view["post_batch"]["command"] = Value::String(recipe.command.clone());
                }
                view
            })
        }
        method::RepoSettingsPreview::NAME => {
            api::call::<method::RepoSettingsPreview, _, _>(params, |p| async move {
                let scope = Scope::new(state.identity(&p.identity)?, p.repo.clone());
                let file = file.clone();
                blocking(move || file.preview(scope, p)).await
            })
            .await
        }
        _ => Err(ErrorObject::new(code::METHOD_NOT_FOUND, "")),
    }
}

pub(crate) async fn apply(
    state: &State,
    file: Option<&Arc<SettingsFile>>,
    params: Value,
) -> Result<Value, ErrorObject> {
    let file = file.ok_or_else(unavailable)?;
    api::call::<method::RepoSettingsApply, _, _>(params, |p| async move {
        let scope = Scope::new(state.identity(&p.identity)?, p.repo.clone());
        file.clone().apply(scope, p).await
    })
    .await
}

fn configured(repo: &Repo) -> RepoSettingsConfigured {
    let budget = repo.budget.unwrap_or_default();
    RepoSettingsConfigured {
        preset: repo.preset.clone(),
        model: repo.model.clone(),
        effort: repo.effort.clone(),
        fallback: repo.fallback.clone(),
        priority: repo.configured_priority(),
        budget_eqv: budget.eqv.map(Wide),
        budget_wall_s: budget.wall.map(|duration| Wide(duration.as_secs())),
        verdict_timeout_s: repo
            .verdict
            .configured_timeout()
            .map(|duration| Wide(duration.as_secs())),
        auto_pause: repo.auto_pause,
    }
}

fn effective(
    name: &str,
    repo: &Repo,
    identity: &Identity,
    config: &Config,
) -> RepoSettingsEffective {
    let settings = bosun_config::resolve(
        &Place {
            repo_name: name,
            repo,
            identity_name: &repo.identity,
            presets: &identity.presets,
            default_preset: identity.default_preset.as_deref(),
            budget: &config.budget,
        },
        &CardKeys::default(),
    );
    let source = |key, explicit| {
        if explicit {
            Source::Repo {
                repo: name.to_owned(),
                key,
            }
        } else {
            Source::Default
        }
    };
    let priority = from_setting(
        Setting {
            value: repo.priority,
            source: source("priority", repo.configured_priority().is_some()),
        },
        std::convert::identity,
    );
    let auto_pause = RepoSetting {
        value: repo.auto_pause(&config.daemon),
        source: if repo.auto_pause.is_none() && repo.worktree.is_none() {
            "`daemon.auto_pause`".to_owned()
        } else {
            source("auto_pause", repo.auto_pause.is_some()).to_string()
        },
    };
    let fallback = RepoSetting {
        source: settings
            .fallback_source()
            .unwrap_or(&Source::Default)
            .to_string(),
        value: settings
            .candidates
            .into_iter()
            .skip(1)
            .filter_map(|candidate| {
                Some(RepoSettingsCandidate {
                    preset: candidate.preset?,
                    provider: candidate.provider,
                    model: candidate.model?,
                    effort: candidate.effort,
                })
            })
            .collect(),
    };
    RepoSettingsEffective {
        preset: preset_setting(settings.preset),
        provider: from_setting(settings.provider, std::convert::identity),
        model: from_setting(settings.model, std::convert::identity),
        effort: from_setting(settings.effort, std::convert::identity),
        fallback,
        priority,
        auto_pause,
        budget_eqv: from_setting(settings.budget_eqv, |count| count.map(Wide)),
        budget_wall_s: from_setting(settings.budget_wall, |value| {
            value.map(|duration| Wide(duration.as_secs()))
        }),
        verdict_timeout_s: RepoSetting {
            value: Wide(settings.verdict_timeout.value.as_secs()),
            source: source(
                "verdict.timeout",
                repo.verdict.configured_timeout().is_some(),
            )
            .to_string(),
        },
    }
}

fn from_setting<T, U>(setting: Setting<T>, value: impl FnOnce(T) -> U) -> RepoSetting<U> {
    RepoSetting {
        value: value(setting.value),
        source: setting.source.to_string(),
    }
}

fn preset_setting(setting: Option<Setting<String>>) -> RepoSetting<Option<String>> {
    setting.map_or_else(
        || RepoSetting {
            value: None,
            source: Source::Default.to_string(),
        },
        |setting| from_setting(setting, Some),
    )
}

fn catalog(identity: &Identity) -> impl Iterator<Item = RepoSettingsCandidate> {
    identity
        .presets
        .iter()
        .map(|(label, preset)| candidate(label, preset))
}

fn candidate(label: &str, preset: &bosun_config::Preset) -> RepoSettingsCandidate {
    RepoSettingsCandidate {
        preset: label.to_owned(),
        provider: preset.provider.clone(),
        model: preset.model.clone(),
        effort: preset.effort.clone(),
    }
}

fn reload(observed: Option<Observation>, stamp: [u8; 32]) -> RepoSettingsReload {
    match observed.filter(|now| now.digest == stamp) {
        Some(now) if now.accepted => RepoSettingsReload::Effective,
        Some(_) => RepoSettingsReload::Refused,
        None => RepoSettingsReload::Pending,
    }
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, ErrorObject> + Send + 'static,
) -> Result<T, ErrorObject> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| unavailable())?
}

fn changed() -> ErrorObject {
    ErrorObject::new(code::REPO_SETTINGS_CHANGED, "")
}
fn invalid() -> ErrorObject {
    ErrorObject::new(code::INVALID_PARAMS, "")
}
fn config_invalid() -> ErrorObject {
    ErrorObject::new(code::REPO_SETTINGS_INVALID, "")
}
fn unavailable() -> ErrorObject {
    ErrorObject::new(code::FAILED, "")
}
