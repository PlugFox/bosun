//! The commit reader of one identity (#23, #26): the commits of its configured repositories,
//! read into its store at start, every [`INTERVAL`], and by every reingest.
//!
//! Only the report reads commits (eqv per commit), so a scan never runs on a report request:
//! a request only reads, and says per repository how the last scan went.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bosun_api::ScanState;
use bosun_store::{Reader, Writer};
use tokio::task::JoinHandle;

use crate::repo_set::RepoSet;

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
}

impl Commits {
    pub(crate) fn new(reader: Reader, writer: Writer, repos: RepoSet) -> Self {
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
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), state);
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
