//! The commit reader of one identity (#23, #26): the commits of its configured repositories,
//! read into its store at start, every [`INTERVAL`], and by every reingest.
//!
//! Reports read the stored commits and the last scan's outcome. The same background scan
//! records the last observed local landing tip for the dashboard's batch check panel.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bosun_api::ScanState;
use bosun_store::{Reader, Writer};
use tokio::task::JoinHandle;

use crate::repo_set::RepoSet;

#[cfg(feature = "web")]
#[derive(Debug)]
struct Tip {
    path: std::path::PathBuf,
    target: Option<String>,
    at: std::time::Instant,
    commit: Option<bosun_store::BatchCheckCommit>,
}

/// How often every repository is scanned.
const INTERVAL: Duration = Duration::from_secs(300);

/// The repositories of one identity and the outcome of each one's last scan.
#[derive(Debug, Clone)]
pub(crate) struct Commits {
    reader: Reader,
    writer: Writer,
    /// The repositories the identity serves now, read at each scan (#10).
    repos: RepoSet,
    /// The last scan of each repository, by name.
    states: Arc<Mutex<BTreeMap<String, ScanState>>>,
    #[cfg(feature = "web")]
    tips: Arc<Mutex<BTreeMap<String, Tip>>>,
    #[cfg(feature = "web")]
    config: crate::state::LiveConfig,
}

impl Commits {
    pub(crate) fn new(
        reader: Reader,
        writer: Writer,
        repos: RepoSet,
        #[cfg(feature = "web")] config: crate::state::LiveConfig,
    ) -> Self {
        let states = repos
            .snapshot()
            .list
            .iter()
            .map(|(name, _)| (name.clone(), ScanState::Pending))
            .collect();
        Self {
            reader,
            writer,
            repos,
            states: Arc::new(Mutex::new(states)),
            #[cfg(feature = "web")]
            tips: Arc::default(),
            #[cfg(feature = "web")]
            config,
        }
    }

    /// Scans every repository the identity serves now once, one after the other, and records
    /// each outcome. A repository that fails does not stop the others.
    pub(crate) async fn refresh(&self) {
        let repos = self.repos.snapshot();
        for (name, _) in &repos.list {
            self.scan(name).await;
        }
    }

    /// Scans the repository `name` once, if the identity serves it now, and records the
    /// outcome: the first scan of a repository a reload added (#10).
    pub(crate) async fn scan(&self, name: &str) {
        let repos = self.repos.snapshot();
        let Some((_, repo)) = repos.list.iter().find(|(n, _)| n == name) else {
            return;
        };
        let state = match bosun_ingest::git::refresh(&self.reader, &self.writer, &repo.path).await {
            Ok(_) => ScanState::Done,
            Err(e) => ScanState::Failed {
                error: e.to_string(),
            },
        };
        self.record(name, &repo.path, state);
        #[cfg(feature = "web")]
        self.observe_tip(name, repo).await;
    }

    /// Records a local tip during the background scan for read-only Progress requests.
    #[cfg(feature = "web")]
    pub(crate) async fn observe_tip(&self, name: &str, admitted: &bosun_config::Repo) {
        let at = std::time::Instant::now();
        let config = self.config.snapshot();
        let repo = config
            .repos
            .get(name)
            .filter(|repo| repo.identity == admitted.identity && repo.key == admitted.key)
            .unwrap_or(admitted);
        let commit = crate::overview::local_tip(repo).await;
        let mut tips = self.tips.lock().unwrap_or_else(PoisonError::into_inner);
        if tips.get(name).is_none_or(|tip| tip.at < at)
            && self
                .repos
                .snapshot()
                .list
                .iter()
                .any(|(n, r)| n == name && r.key == repo.key)
        {
            tips.insert(
                name.to_owned(),
                Tip {
                    path: repo.path.clone(),
                    target: repo.landing.target.clone(),
                    at,
                    commit,
                },
            );
        }
    }

    #[cfg(feature = "web")]
    pub(crate) fn observed_tip(
        &self,
        name: &str,
        repo: &bosun_config::Repo,
    ) -> Option<bosun_store::BatchCheckCommit> {
        let tips = self.tips.lock().unwrap_or_else(PoisonError::into_inner);
        let tip = tips.get(name)?;
        if tip.path == repo.path
            && tip.target == repo.landing.target
            && tip.at.elapsed() < INTERVAL * 2
        {
            tip.commit.clone()
        } else {
            None
        }
    }

    /// Records `state`, the outcome of a scan of the repository `name` at `path`, only while
    /// the identity still serves it there: a scan that ends after its repository was dropped
    /// ([`Commits::forget`], which comes after its removal from the set) leaves nothing. The
    /// set is read under the lock `forget` takes, so a drop is either seen here or forgets
    /// what this inserts.
    fn record(&self, name: &str, path: &std::path::Path, state: ScanState) {
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        // Mutant (`mutant_commits_scan_after_forget_kept`): the outcome is kept whatever the
        // set holds, and a dropped repository has a scan state again.
        let served = bosun_mutant::mutant!("mutant_commits_scan_after_forget_kept")
            || self
                .repos
                .snapshot()
                .list
                .iter()
                .any(|(n, repo)| n == name && repo.path == path);
        if served {
            states.insert(name.to_owned(), state);
        }
    }

    /// Scans now and then every [`INTERVAL`] until the task is aborted.
    pub(crate) fn spawn(&self) -> JoinHandle<()> {
        let commits = self.clone();
        tokio::spawn(async move {
            loop {
                commits.refresh().await;
                tokio::time::sleep(INTERVAL).await;
            }
        })
    }

    /// Forgets the scans of the repository `name`, no longer served (#10).
    pub(crate) fn forget(&self, name: &str) {
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        #[cfg(feature = "web")]
        self.tips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
    }

    /// The last scan of the repository named `name`.
    pub(crate) fn state(&self, name: &str) -> ScanState {
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
            .unwrap_or(ScanState::Pending)
    }
}

#[cfg(test)]
mod tests {
    use bosun_api::ScanState;
    use bosun_config::SystemProbe;

    /// #10: the outcome of a scan that ends after its repository left the identity's set and
    /// was forgotten is not kept: the repository has no scan state, `Pending` when asked.
    #[tokio::test]
    async fn a_scan_ending_after_its_repository_is_dropped_leaves_no_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for sub in ["claude/projects", "db", "demo"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let text = format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
             github_login = 'synthetic-login'\n\n\
             [repo.demo]\npath = '{}'\nidentity = 'test'\n",
            root.join("claude").display(),
            root.join("db").join("bosun.db").display(),
            root.join("demo").display(),
        );
        let path = root.join("config.toml");
        std::fs::write(&path, text).unwrap();
        let config = bosun_config::load(&path, &SystemProbe::new()).unwrap();
        let demo = config.repos["demo"].path.clone();
        let identities =
            crate::state::open(&config, "test-epoch", crate::events::Options::default())
                .await
                .map_err(|(_, e)| e)
                .unwrap();
        let commits = identities["test"].commits.clone();

        commits.record("demo", &demo, ScanState::Done);
        // The identity's own scan of `demo` (not a git repository) may record `Failed` after.
        assert_ne!(commits.state("demo"), ScanState::Pending, "still served");

        // Dropped as `Loops::drop_repo` drops it, then the scan in flight ends.
        assert!(identities["test"].repos.remove("demo"));
        commits.forget("demo");
        commits.record("demo", &demo, ScanState::Done);
        assert_eq!(commits.state("demo"), ScanState::Pending);
        assert!(
            !commits.states.lock().unwrap().contains_key("demo"),
            "no state is kept"
        );
        crate::state::shut_down(identities).await;
    }
}
