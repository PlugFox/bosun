//! The repositories one identity serves now (#10): one set per identity, which the API, the
//! commit reader and heat read at each use, so a repository the set gains or loses is seen by
//! all of them at their next use.
//!
//! Each repository's board is built once, when it enters the set, and shared by its loop and
//! the API (#111).

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use bosun_config::Repo;

use crate::executor::board::Board;

/// The repositories of one identity, by name, and the board of each.
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    /// The repositories bound to the identity, in name order (as `config.repos` is).
    pub(crate) list: Vec<(String, Repo)>,
    /// The board of each of [`Snapshot::list`], built once and shared by its loop and the API
    /// (#111); the error says why a repository has none this version reads.
    pub(crate) boards: BTreeMap<String, Result<Board, String>>,
}

/// The repositories one identity serves now. Clones share one set. Every reader takes a
/// [`RepoSet::snapshot`] when it runs and never keeps a copy, so a repository the set gains or
/// loses is seen by the API, the commit reader and heat at their next use.
#[derive(Debug, Clone)]
pub(crate) struct RepoSet(Arc<RwLock<Arc<Snapshot>>>);

impl RepoSet {
    /// The set of the repositories `list` (in name order) with their boards `boards`.
    pub(crate) fn new(
        list: Vec<(String, Repo)>,
        boards: BTreeMap<String, Result<Board, String>>,
    ) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(Snapshot { list, boards }))))
    }

    /// The repositories as they are now. A later change of the set leaves it as it is.
    pub(crate) fn snapshot(&self) -> Arc<Snapshot> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Adds the repository `name` with its board, replacing one of that name.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the reload starts and stops loops (#10)")
    )]
    pub(crate) fn insert(&self, name: &str, repo: Repo, board: Result<Board, String>) {
        let mut guard = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let mut next = Snapshot::clone(&guard);
        match next.list.binary_search_by(|(n, _)| n.as_str().cmp(name)) {
            Ok(at) => next.list[at].1 = repo,
            Err(at) => next.list.insert(at, (name.to_owned(), repo)),
        }
        next.boards.insert(name.to_owned(), board);
        *guard = Arc::new(next);
    }

    /// Takes the repository `name` out of the set: whether it was in it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the reload starts and stops loops (#10)")
    )]
    pub(crate) fn remove(&self, name: &str) -> bool {
        let mut guard = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = guard.list.iter().position(|(n, _)| n == name) else {
            return false;
        };
        let mut next = Snapshot::clone(&guard);
        next.list.remove(at);
        next.boards.remove(name);
        *guard = Arc::new(next);
        true
    }
}

#[cfg(test)]
mod tests {
    use bosun_api::ScanState;
    use bosun_config::SystemProbe;

    /// Runs `git init` in `dir`.
    fn git_init(dir: &std::path::Path) {
        let out = std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    /// #10: a repository inserted into an identity's set is evaluated by heat and scanned by
    /// the commit reader, both built before it was inserted; once it is removed, heat no longer
    /// knows it.
    #[tokio::test]
    async fn the_commit_reader_and_heat_read_the_repositories_the_identity_serves_now() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for sub in ["claude/projects", "db", "demo", "beta"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        git_init(&root.join("demo"));
        git_init(&root.join("beta"));
        let identity = format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\
             github_login = 'synthetic-login'\n\n",
            root.join("claude").display(),
            root.join("db").join("bosun.db").display(),
        );
        let demo = format!(
            "[repo.demo]\npath = '{}'\nidentity = 'test'\n\
             queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n\n",
            root.join("demo").display(),
            root.join("demo.board.toml").display(),
        );
        let beta = format!(
            "[repo.beta]\npath = '{}'\nidentity = 'test'\n\n",
            root.join("beta").display(),
        );
        let path = root.join("config.toml");
        std::fs::write(&path, format!("{identity}{demo}")).unwrap();
        let config = bosun_config::load(&path, &SystemProbe::new()).unwrap();
        let with_beta =
            bosun_config::parse(&format!("{identity}{demo}{beta}"), &SystemProbe::new()).unwrap();
        let beta_repo = with_beta.repos["beta"].clone();

        let identities =
            crate::state::open(&config, "test-epoch", crate::events::Options::default())
                .await
                .map_err(|(_, e)| e)
                .unwrap();
        let served = &identities["test"];
        let now = 1_000_000;

        let missing = served.heat.evaluate("test", Some("beta"), now).await;
        assert!(
            missing.as_ref().is_err_and(|e| e.contains("beta")),
            "{missing:?}"
        );

        let board = crate::executor::board::Board::of(&with_beta, &beta_repo);
        let beta_key = beta_repo.key.clone();
        served.repos.insert("beta", beta_repo, board);
        let evaluated = served
            .heat
            .evaluate("test", Some("beta"), now)
            .await
            .unwrap();
        // Heat names a repository's evaluation by its path key.
        assert_eq!(evaluated.len(), 1);
        assert_eq!(evaluated[0].0, beta_key);
        served.commits.refresh().await;
        assert_ne!(served.commits.state("beta"), ScanState::Pending);
        let names: Vec<String> = served
            .repos
            .snapshot()
            .list
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(names, ["beta", "demo"]);

        assert!(served.repos.remove("beta"));
        let missing = served.heat.evaluate("test", Some("beta"), now).await;
        assert!(
            missing.as_ref().is_err_and(|e| e.contains("beta")),
            "{missing:?}"
        );
        assert!(!served.repos.remove("beta"));

        crate::state::shut_down(identities).await;
    }
}
