//! Verify exact local landings after a fresh poll sees a drained queue.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bosun_config::{PostBatch, Repo};
use bosun_git::Git;
use bosun_queue::{Changes, Column};
use bosun_runner::verdict::{Limits, Outcome, VerdictRun, VerdictSpec};
use bosun_store::{BatchCheckCommit, BatchCheckOutcome};

use super::{
    ItemId, Loop, Shared, Signal, Stepped, StoredItem, Task, Write, blocking, lookup, watch,
};

const CHECKOUT_TIMEOUT: Duration = Duration::from_mins(5);
const PINNED_HEAD: &str = "git rev-parse --verify HEAD^{commit}";
const FAILED: BatchCheckOutcome = BatchCheckOutcome::Failed { exit_code: None };

/// A repository opts into exact batch results through a recipe on its executor queue.
pub(crate) fn recipe(repo: &Repo) -> Option<&PostBatch> {
    repo.queue.as_ref()?;
    repo.post_batch.as_ref()
}

impl Loop {
    /// A local landing is evidence only when its item actually takes the Landed arrow.
    pub(super) async fn batch_check_candidate(
        &self,
        stepped: &Stepped,
    ) -> Result<Option<Write>, bosun_store::Error> {
        let name = &self.shared.options.repo;
        let config = self.config();
        let (Some((repo, _)), Some(claimed)) = (
            lookup(&config, name),
            self.current.as_ref().and_then(|cur| cur.claimed.clone()),
        ) else {
            return Ok(None);
        };
        if recipe(repo).is_none()
            || repo.key != claimed.repo_at_claim.key
            || repo.identity != claimed.repo_at_claim.identity
        {
            return Ok(None);
        }

        let item = &stepped.item.id;
        let commit = if claimed.worktree.is_some() {
            self.shared
                .deps
                .reader
                .landing(item)
                .await?
                .filter(|row| {
                    row.attempt == stepped.transition.attempt
                        && row.delivered_ms.is_some()
                        && row.pr_number.is_none()
                })
                .and_then(|row| row.landed_sha)
        } else {
            // In place, the session already advanced the user's branch. The passing
            // attempt's recorded head must still be there and carry the item's trailer.
            let runs = self.shared.deps.reader.runs(item).await?;
            let Some(head) = runs
                .into_iter()
                .rev()
                .find(|run| run.attempt == stepped.transition.attempt)
                .and_then(|run| run.head_sha)
                .filter(|head| head != &claimed.base.head)
            else {
                return Ok(None);
            };
            let item = item.clone();
            blocking(move || {
                let git = Git::new(&claimed.workdir);
                let branch = git.optional(&["symbolic-ref", "--quiet", "HEAD"]).ok()?;
                if branch != claimed.base.branch || super::git::head(&git).ok()? != head {
                    return None;
                }
                let trailer = git
                    .run(
                        &[
                            "show",
                            "-s",
                            "--format=%(trailers:key=Item,valueonly)",
                            &head,
                        ],
                        None,
                    )
                    .ok()?;
                (trailer.trim() == item.0).then_some(head)
            })
            .await
        };
        Ok(commit
            .as_deref()
            .and_then(BatchCheckCommit::parse)
            .map(|commit| Write::BatchCheckCandidate {
                repo: name.clone(),
                path: repo.key.clone(),
                commit,
            }))
    }

    pub(super) async fn observe_batch_queue(
        &mut self,
        repo: &Repo,
        changes: &Changes,
        stored: &BTreeMap<ItemId, StoredItem>,
        acted: bool,
    ) {
        let name = &self.shared.options.repo;
        let Some(recipe) = recipe(repo) else {
            return;
        };
        let clock = &self.shared.deps.clock;
        let drained = self.current.is_none()
            && !self.waiting
            && !acted
            && !stored.values().any(|s| s.item.state.is_active())
            && !changes.cards.iter().any(|card| {
                !card.closed
                    && matches!(
                        card.column,
                        Column::Ready | Column::InProgress | Column::Verify
                    )
            });
        // Mutant (`mutant_follow_batch_starts_during_work`): consider a busy queue drained.
        let drained = drained || bosun_mutant::mutant!("mutant_follow_batch_starts_during_work");
        if !drained || self.hold(clock.wall_ms()).is_some() {
            self.stop_batch_check().await;
            return;
        }
        if self
            .batch_check
            .as_ref()
            .is_some_and(|task| !task.handle.is_finished())
        {
            return;
        }
        self.batch_check = None;
        match self
            .shared
            .deps
            .reader
            .has_pending_batch_check(name, &repo.key)
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.halt("the next post-batch check", &e.to_string());
                return;
            }
        }
        let lease = if let Some(build) = repo
            .worktree
            .as_ref()
            .and_then(|wt| wt.shared_build.as_ref())
        {
            match self.shared.deps.leases.try_batch_check(
                name,
                &repo.identity,
                build.resource.clone(),
            ) {
                Ok(Some(lease)) => Some(lease),
                Ok(None) => return,
                Err(e) => {
                    self.shared
                        .trouble(format!("the post-batch build lease: {e}"));
                    return;
                }
            }
        } else {
            None
        };
        if self.config.has_changed().unwrap_or(true) || self.hold(clock.wall_ms()).is_some() {
            return;
        }
        let (kill, signal) = watch::channel(Signal::Run);
        let (shared, repo, recipe) = (self.shared.clone(), repo.clone(), recipe.clone());
        let handle = tokio::spawn(async move {
            let _lease = lease;
            if let Err(e) = verify(&shared, &repo, &recipe, signal).await {
                shared.trouble(format!("recording the post-batch check: {e}"));
            }
        });
        self.batch_check = Some(Task { kill, handle });
    }

    pub(super) async fn stop_batch_check(&mut self) {
        if let Some(mut task) = self.batch_check.take() {
            let _ = task.kill.send(Signal::Kill);
            let _ = (&mut task.handle).await;
        }
    }
}

async fn verify(
    shared: &Shared,
    repo: &Repo,
    recipe: &PostBatch,
    mut kill: watch::Receiver<Signal>,
) -> Result<(), bosun_store::Error> {
    let clock = &shared.deps.clock;
    let writer = &shared.deps.writer;
    let Some((commit, attempt)) = writer
        .admit_batch_check(&shared.options.repo, &repo.key, clock.wall_ms())
        .await?
    else {
        return Ok(());
    };
    if !writer.start_batch_check(&attempt, clock.wall_ms()).await? {
        return Ok(());
    }
    let outcome = match run_checkout(shared, repo, recipe, &commit, &mut kill).await {
        _ if *kill.borrow() != Signal::Run => BatchCheckOutcome::Interrupted,
        Ok(()) => BatchCheckOutcome::Passed,
        Err(outcome) => outcome,
    };
    // Persist a structured diagnostic only. The recipe's output is never forwarded.
    writer
        .finish_batch_check(&attempt, clock.wall_ms(), outcome, "")
        .await?;
    Ok(())
}

async fn run_checkout(
    shared: &Shared,
    repo: &Repo,
    recipe: &PostBatch,
    commit: &BatchCheckCommit,
    kill: &mut watch::Receiver<Signal>,
) -> Result<(), BatchCheckOutcome> {
    let shell = bosun_queue::lint::verdict_shell(repo.verdict.shell.as_deref().map(Path::new))
        .ok_or(FAILED)?;
    let temp = tempfile::Builder::new()
        .prefix("bosun-batch-")
        .tempdir()
        .map_err(|_| FAILED)?;
    let cwd = private_dir(temp.path(), "checkout")?;
    let home = private_dir(temp.path(), "home")?;
    let scratch = private_dir(temp.path(), "temp")?;
    let env = recipe_env(std::env::vars_os(), &home, &scratch);
    let spec = VerdictSpec {
        shell,
        command: PINNED_HEAD.to_owned(),
        env,
        cwd,
        timeout: CHECKOUT_TIMEOUT,
        limits: Limits::default(),
        unready_exit: None,
    };
    let mut setup = spec.clone();
    setup.command = format!(
        "git clone -q --local --no-hardlinks --dissociate --no-checkout --no-recurse-submodules --template= -- \"$SOURCE\" . \
         && git remote remove origin \
         && git -c core.hooksPath=\"$GIT_CONFIG_GLOBAL\" checkout -q --detach \"$REVISION\" \
         && {PINNED_HEAD}"
    );
    setup.env.extend([
        ("SOURCE".into(), repo.path.clone().into_os_string()),
        ("REVISION".into(), commit.as_str().into()),
    ]);
    let prepared = run_process(shared, &setup, kill).await?;
    if !pinned(&prepared, commit) {
        return Err(FAILED);
    }

    let mut recipe_spec = spec.clone();
    recipe_spec.command.clone_from(&recipe.command);
    recipe_spec.timeout = recipe.timeout;
    if let Some(build) = super::workspace::build_env(repo).filter(|(name, _)| {
        let key = name.to_string_lossy().to_ascii_uppercase();
        !key.starts_with("BOSUN_")
            && !key.starts_with("GIT_")
            && !matches!(key.as_str(), "BASH_ENV" | "CDPATH" | "ENV")
            && !recipe_spec
                .env
                .iter()
                .any(|(set, _)| set.eq_ignore_ascii_case(name))
    }) {
        recipe_spec.env.push(build);
    }
    let tested = run_process(shared, &recipe_spec, kill).await?;
    if tested.outcome != Outcome::Pass {
        return Err(BatchCheckOutcome::Failed {
            exit_code: tested.exit.code,
        });
    }
    let after = run_process(shared, &spec, kill).await?;
    pinned(&after, commit).then_some(()).ok_or(FAILED)
}

async fn run_process(
    shared: &Shared,
    spec: &VerdictSpec,
    kill: &mut watch::Receiver<Signal>,
) -> Result<VerdictRun, BatchCheckOutcome> {
    match bosun_runner::verdict::run_until(
        shared.deps.spawner.as_ref(),
        spec,
        super::verdict::killed(kill),
    )
    .await
    {
        Ok(Some(report)) if report.outcome == Outcome::Timeout => Err(BatchCheckOutcome::TimedOut),
        Ok(Some(report)) => Ok(report),
        Ok(None) => Err(BatchCheckOutcome::Interrupted),
        Err(_) => Err(FAILED),
    }
}

fn pinned(run: &VerdictRun, commit: &BatchCheckCommit) -> bool {
    run.outcome == Outcome::Pass && run.stdout.text.trim() == commit.as_str()
}

fn private_dir(root: &Path, name: &str) -> Result<PathBuf, BatchCheckOutcome> {
    let path = root.join(name);
    std::fs::create_dir(&path)
        .map(|()| path)
        .map_err(|_| FAILED)
}

fn recipe_env(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    home: &Path,
    temp: &Path,
) -> Vec<(OsString, OsString)> {
    let mut env = inherited
        .into_iter()
        .filter(|(name, _)| {
            // Mutant (`mutant_follow_batch_keeps_secrets`): copy the ambient environment.
            bosun_mutant::mutant!("mutant_follow_batch_keeps_secrets")
                || ["PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT"]
                    .iter()
                    .any(|key| name.eq_ignore_ascii_case(key))
        })
        .collect::<Vec<_>>();
    env.extend([
        ("HOME".into(), home.as_os_str().into()),
        ("USERPROFILE".into(), home.as_os_str().into()),
        ("XDG_CONFIG_HOME".into(), home.as_os_str().into()),
        ("TMP".into(), temp.as_os_str().into()),
        ("TEMP".into(), temp.as_os_str().into()),
        ("TMPDIR".into(), temp.as_os_str().into()),
        ("GIT_CONFIG_GLOBAL".into(), bosun_git::NO_HOOKS.into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_NO_REPLACE_OBJECTS".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
    ]);
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn post_batch_verification_scrubs_the_recipe_process_environment() {
        let temp = tempfile::tempdir().unwrap();
        let home = private_dir(temp.path(), "private-home").unwrap();
        let scratch = private_dir(temp.path(), "private-temp").unwrap();
        let names = [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GIT_DIR",
            "GIT_CONFIG_COUNT",
            "TELEGRAM_BOT_TOKEN",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "GH_CONFIG_DIR",
            "BOSUN_CONTROL_TOKEN",
            "BOSUN_AGENT_CREDENTIAL",
            "BOSUN_ENDPOINT",
        ];
        let inherited = names
            .iter()
            .map(|name| ((*name).into(), "synthetic-secret".into()))
            .chain([
                ("HOME".into(), "synthetic-identity-home".into()),
                ("USERPROFILE".into(), "synthetic-identity-home".into()),
            ]);
        let command = format!(
            "for key in {}; do printenv \"$key\" >/dev/null && exit 43; done; \
             test -d \"$HOME\" && test -d \"$USERPROFILE\" && test -d \"$TMPDIR\"",
            names.join(" ")
        );
        let shell = bosun_queue::lint::verdict_shell(None).unwrap();
        let spec = VerdictSpec {
            shell,
            command,
            env: recipe_env(
                std::env::vars_os()
                    .filter(|(name, _)| {
                        name.eq_ignore_ascii_case("PATH") || name.eq_ignore_ascii_case("SystemRoot")
                    })
                    .chain(inherited),
                &home,
                &scratch,
            ),
            cwd: temp.path().to_owned(),
            timeout: Duration::from_secs(20),
            limits: Limits::default(),
            unready_exit: None,
        };
        let result = bosun_runner::verdict::run(&bosun_proc::NativeSpawner, &spec)
            .await
            .unwrap();
        assert_eq!(
            result.outcome,
            Outcome::Pass,
            "exit code: {:?}",
            result.exit.code
        );
    }
}
