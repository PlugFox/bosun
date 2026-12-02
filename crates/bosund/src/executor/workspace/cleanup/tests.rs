//! Synthetic workspaces, accessed through the local API test harness.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bosun_api::{
    CleanupApplyOutcome, CleanupEntry, CleanupInventory, CleanupKind, CleanupReason,
    CleanupRefusal, Method, method,
};
use bosun_core::{Ctx, Event, Item, ItemId, step};
use bosun_git::Git;
use bosun_store::{NewItem, NewWorktree, WorktreeKind, WorktreeState, Write};
use serde_json::json;

use super::{CLONE, Workspace, fs, reparse, worktree};
use crate::view_tests::World;

const THEN: i64 = 1_700_000_000_000;

pub(crate) struct Fixture {
    pub(crate) world: World,
    _workspace: tempfile::TempDir,
    repo: bosun_config::Repo,
    pub(crate) root: PathBuf,
    clone: PathBuf,
    base: String,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let world = World::with_repos(
            "[resource.rig]\nkind = 'device'\n",
            false,
            &[("alpha", "a"), ("beta", "b"), ("gamma", "a")],
        )
        .await;
        let user = world.config().repos["alpha"].path.clone();
        // Pinning ancestors needs directory access all the way to the drive root. The
        // unattended sandbox can restrict access to ancestors of the system temp directory.
        let workspace = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = workspace.path().join("worktrees");
        // On macOS the temporary directory path may start at /var through /private.
        #[cfg(unix)]
        let root = root
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("worktrees");
        let config = fs::read_to_string(user.with_file_name("config.toml")).unwrap();
        let config = format!(
            concat!(
                "{}\n[repo.alpha.worktree]\nroot = '{}'\n\n",
                "[repo.alpha.worktree.shared_build]\ndir = '{}'\nresource = 'rig'\n",
            ),
            config,
            root.display(),
            user.with_file_name("shared").display(),
        );
        let mut config = bosun_config::parse(&config, &bosun_config::SystemProbe::new()).unwrap();
        let repo = config.repos.get_mut("alpha").unwrap();
        repo.worktree
            .as_mut()
            .unwrap()
            .shared_build
            .as_mut()
            .unwrap()
            .dir = root.join("shared-target");
        let repo = repo.clone();
        // Put the neighboring identity under the selected root to exercise exclusion even
        // during shallow discovery. The other repository of this identity is a sibling.
        for (name, identity, other_root) in [
            ("beta", "b", root.join("beta")),
            ("gamma", "a", root.with_file_name("more-worktrees")),
        ] {
            let repo = config.repos.get_mut(name).unwrap();
            fs::create_dir_all(other_root.join("private")).unwrap();
            repo.worktree = Some(bosun_config::Worktree::at(other_root));
            let repos = &world.state.identities[identity].repos;
            let board = repos.snapshot().boards[name].clone();
            repos.insert(name, repo.clone(), board);
        }
        let repos = &world.state.identities["a"].repos;
        let board = repos.snapshot().boards["alpha"].clone();
        repos.insert("alpha", repo.clone(), board);
        world.reload(config).await;

        git(&repo.path, &["init", "--quiet", "-b", "main"]);
        git(&repo.path, &["config", "user.name", "Cleanup Fixture"]);
        git(&repo.path, &["config", "user.email", "fixture@example.com"]);
        fs::create_dir(repo.path.join("src")).unwrap();
        fs::write(repo.path.join("src/main.txt"), "initial\n").unwrap();
        git(&repo.path, &["add", "."]);
        git(&repo.path, &["commit", "--quiet", "-m", "Initial"]);
        let base = git(&repo.path, &["rev-parse", "HEAD"]);
        let clone = Workspace::of(&repo)
            .unwrap()
            .ensure_clone()
            .unwrap()
            .repo()
            .to_owned();
        assert_eq!(clone, root.join(CLONE));
        fs::create_dir_all(root.join("shared-target").join("private")).unwrap();
        Self {
            world,
            _workspace: workspace,
            repo,
            root,
            clone,
            base,
        }
    }

    pub(crate) async fn add(
        &self,
        number: u32,
        kind: WorktreeKind,
        active: bool,
    ) -> (ItemId, worktree::Worktree) {
        let item = ItemId::new(format!("alpha#{number}"));
        let branch = format!("bosun/alpha-{number}");
        let path = self.root.join(format!("alpha-{number}"));
        git(
            &self.clone,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                path.to_str().unwrap(),
                "main",
            ],
        );
        let admin = super::super::find_worktree_admin(&Git::new(&self.clone), &path).unwrap();
        let mut writes = vec![Write::Item(NewItem {
            item: item.clone(),
            name: "alpha".to_owned(),
            repo: self.repo.key.clone(),
            card_key: Some(number.to_string()),
            at_ms: THEN,
        })];
        if active {
            writes.push(Write::Transition {
                stepped: step(&Item::new(item.clone()), &Event::Claim, &Ctx::at(THEN)).unwrap(),
                at_ms: THEN,
            });
        }
        writes.push(Write::Worktree(NewWorktree {
            item: item.clone(),
            path: path.display().to_string(),
            // Exercise both current records and the older rows without an admin column.
            admin: (kind == WorktreeKind::Item).then(|| admin.display().to_string()),
            branch: branch.clone(),
            base_sha: self.base.clone(),
            kind,
            user_base_json: None,
            created_ms: THEN,
        }));
        self.write(writes).await;
        (
            item,
            worktree::Worktree {
                path,
                admin: Some(admin),
                branch,
                base: self.base.clone(),
            },
        )
    }

    async fn write(&self, writes: Vec<Write>) {
        self.world.state.identities["a"]
            .store
            .writer()
            .write(writes)
            .await
            .unwrap();
    }

    pub(crate) async fn quarantine(&self, worktree: &worktree::Worktree) {
        git(
            &self.clone,
            &["worktree", "remove", worktree.path.to_str().unwrap()],
        );
        git(&self.clone, &["branch", "-D", &worktree.branch]);
        fs::create_dir(&worktree.path).unwrap();
        fs::write(
            worktree.path.with_extension("quarantined"),
            format!(
                "This worktree could not be removed and is quarantined: fixture\nbranch: {}\nbase: {}\n",
                worktree.branch, worktree.base
            ),
        ).unwrap();
        self.write(vec![Write::WorktreeEnded {
            path: worktree.path.display().to_string(),
            state: WorktreeState::Quarantined,
            blocking: None,
            error: None,
            bytes: None,
            at_ms: THEN + 20,
        }])
        .await;
    }

    async fn inventory(&self, repo: Option<&str>) -> CleanupInventory {
        let json = self
            .world
            .ok(
                method::CleanupInventory::NAME,
                json!({"identity": "a", "repo": repo}),
            )
            .await;
        serde_json::from_value(json).unwrap()
    }

    async fn ledger(&self) -> Vec<bosun_store::WorktreeRow> {
        self.world.state.identities["a"]
            .store
            .reader()
            .worktree_ledger()
            .await
            .unwrap()
    }

    async fn apply(&self, id: &str, confirm: Option<bool>) -> CleanupApplyOutcome {
        let mut params = json!({"identity": "a", "repo": "alpha", "candidate_id": id});
        if let Some(confirm) = confirm {
            params["confirm"] = json!(confirm);
        }
        serde_json::from_value(self.world.ok(method::CleanupApply::NAME, params).await).unwrap()
    }
}

fn git(path: &Path, args: &[&str]) -> String {
    let out = Git::new(path).command_with_args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[derive(Debug, PartialEq, Eq)]
enum Snapshot {
    Directory,
    File(Vec<u8>),
    Link(PathBuf),
}

/// Capture names and contents, including admin indexes and local config, without following links.
fn snapshot(path: &Path) -> BTreeMap<PathBuf, Snapshot> {
    let mut seen = BTreeMap::new();
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path).unwrap();
        let entry = if reparse(&meta) {
            Snapshot::Link(fs::read_link(&path).unwrap())
        } else if meta.is_dir() {
            pending.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            Snapshot::Directory
        } else {
            Snapshot::File(fs::read(&path).unwrap())
        };
        seen.insert(path, entry);
    }
    seen
}

fn entry<'a>(inventory: &'a CleanupInventory, path: &Path) -> &'a CleanupEntry {
    inventory
        .entries
        .iter()
        .find(|entry| Path::new(&entry.path) == path)
        .unwrap_or_else(|| panic!("missing {} in {inventory:#?}", path.display()))
}

fn expect(inventory: &CleanupInventory, path: &Path, reason: CleanupReason) {
    let found = entry(inventory, path);
    assert_eq!(found.reason, reason, "{found:#?}");
    assert_eq!(found.protected, reason.protected(), "{found:#?}");
}

#[tokio::test]
async fn cleanup_inventory_protects_live_worktrees() {
    let fixture = Fixture::new().await;
    let (_, live) = fixture.add(1, WorktreeKind::Item, true).await;
    let (_, open) = fixture.add(2, WorktreeKind::Verdict, false).await;
    fixture.world.state.identities["a"]
        .start_worktrees("alpha")
        .opened(&open.path);
    let report = fixture.inventory(Some("alpha")).await;
    expect(&report, &live.path, CleanupReason::Active);
    expect(&report, &open.path, CleanupReason::Active);
}

#[tokio::test]
async fn cleanup_inventory_reports_only_scoped_candidates_and_leaves_the_fixture_unchanged() {
    let fixture = Fixture::new().await;
    let (_, clean) = fixture.add(1, WorktreeKind::Verdict, false).await;
    let (_, dirty) = fixture.add(2, WorktreeKind::Item, false).await;
    let (_, unmerged) = fixture.add(3, WorktreeKind::Item, false).await;
    let (_, gone) = fixture.add(4, WorktreeKind::Verdict, false).await;
    let (_, locked) = fixture.add(5, WorktreeKind::Item, false).await;
    let (leased_item, leased) = fixture.add(6, WorktreeKind::Item, false).await;
    let (_, quarantine) = fixture.add(7, WorktreeKind::Verdict, false).await;

    fs::write(dirty.path.join("src/main.txt"), "local edit\n").unwrap();
    git(
        &unmerged.path,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Unmerged",
        ],
    );
    let parked = fixture.root.with_file_name("gone-checkout");
    fs::rename(&gone.path, &parked).unwrap();
    git(
        &fixture.clone,
        &["worktree", "lock", locked.path.to_str().unwrap()],
    );
    fixture.quarantine(&quarantine).await;
    let unknown = fixture.root.join("unknown");
    fs::create_dir_all(unknown.join("arbitrary/subdir")).unwrap();
    fs::write(unknown.join("arbitrary/subdir/keep.txt"), "leave me\n").unwrap();
    fixture
        .world
        .state
        .leases
        .clone()
        .acquire(crate::leases::Request {
            holder: crate::leases::Holder::Item(leased_item),
            names: vec!["rig".to_owned()],
            repo: "alpha".to_owned(),
            identity: "a".to_owned(),
            writer: None,
        })
        .await
        .unwrap();
    fixture
        .write(vec![Write::WorktreeBytes {
            path: clean.path.display().to_string(),
            bytes: 4096,
        }])
        .await;

    let other = fixture.root.with_file_name("more-worktrees");
    let paths = [&fixture.root, &fixture.repo.path, &parked, &other];
    let before = paths.map(|path| snapshot(path));
    let refs = [&fixture.clone, &fixture.repo.path].map(|repo| git(repo, &["show-ref"]));
    let ledger = fixture.ledger().await;
    let report = fixture.inventory(Some("alpha")).await;
    assert_eq!(report.identity, "a");
    assert_eq!(report.entries.len(), 8, "{report:#?}");
    assert!(report.entries.iter().all(|entry| entry.repo == "alpha"));
    expect(&report, &clean.path, CleanupReason::CleanMerged);
    assert_eq!(
        entry(&report, &clean.path).kind,
        CleanupKind::VerdictCheckout
    );
    assert_eq!(entry(&report, &clean.path).bytes, Some(4096));
    assert!(entry(&report, &clean.path).age_ms.unwrap() > 0);
    expect(&report, &dirty.path, CleanupReason::Dirty);
    expect(&report, &unmerged.path, CleanupReason::Unmerged);
    expect(
        &report,
        gone.admin.as_deref().unwrap(),
        CleanupReason::StaleAdmin,
    );
    expect(&report, &locked.path, CleanupReason::Retained);
    expect(&report, &leased.path, CleanupReason::Leased);
    expect(&report, &quarantine.path, CleanupReason::EmptyQuarantine);
    expect(&report, &unknown, CleanupReason::Unresolved);

    let all = fixture.inventory(None).await;
    assert!(all.entries.iter().any(|entry| entry.repo == "gamma"));
    assert!(all.entries.iter().all(|entry| entry.repo != "beta"));
    let denied = fixture
        .world
        .call(
            method::CleanupInventory::NAME,
            json!({"identity": "a", "repo": "beta"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], bosun_api::rpc::code::INVALID_PARAMS);
    assert_eq!(paths.map(|path| snapshot(path)), before);
    assert_eq!(
        [&fixture.clone, &fixture.repo.path].map(|repo| git(repo, &["show-ref"])),
        refs
    );
    assert_eq!(fixture.ledger().await, ledger);
}

fn link_dir(to: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
}

#[tokio::test]
async fn cleanup_inventory_refuses_an_escaped_path() {
    let fixture = Fixture::new().await;
    let (_, escaped) = fixture.add(1, WorktreeKind::Item, false).await;
    let outside = fixture.root.with_file_name("escaped-checkout");
    fs::rename(&escaped.path, &outside).unwrap();
    link_dir(&outside, &escaped.path);
    let (_, nested) = fixture.add(2, WorktreeKind::Item, false).await;
    let outside_src = fixture.root.with_file_name("escaped-src");
    fs::rename(nested.path.join("src"), &outside_src).unwrap();
    link_dir(&outside_src, &nested.path.join("src"));
    let gone = fixture.root.with_file_name("dangling-target");
    fs::create_dir(&gone).unwrap();
    let dangling = fixture.root.join("dangling");
    link_dir(&gone, &dangling);
    fs::remove_dir(&gone).unwrap();

    let before = [&fixture.root, &outside, &outside_src].map(|path| snapshot(path));
    let spawned = bosun_git::watch_spawns(&escaped.path);
    let report = fixture.inventory(Some("alpha")).await;
    expect(&report, &escaped.path, CleanupReason::OutsideRoot);
    expect(&report, &nested.path, CleanupReason::OutsideRoot);
    expect(&report, &dangling, CleanupReason::Unresolved);
    assert_eq!(spawned.count(), 0);
    assert_eq!(
        [&fixture.root, &outside, &outside_src].map(|path| snapshot(path)),
        before
    );
}

fn refused(reason: CleanupRefusal) -> CleanupApplyOutcome {
    CleanupApplyOutcome::Refused { reason }
}

#[tokio::test]
async fn cleanup_apply_requires_explicit_confirmation() {
    let fixture = Fixture::new().await;
    let (_, stale) = fixture.add(1, WorktreeKind::Item, false).await;
    fixture.quarantine(&stale).await;
    let before = snapshot(&fixture.root);
    let ledger = fixture.ledger().await;
    let preview = fixture.inventory(Some("alpha")).await;
    let candidate = entry(&preview, &stale.path);
    #[cfg(windows)]
    let id = candidate.candidate_id.as_deref().expect("eligible preview");
    #[cfg(not(windows))]
    let id = {
        assert!(candidate.candidate_id.is_none());
        "unavailable"
    };
    for confirm in [None, Some(false)] {
        assert_eq!(
            fixture.apply(id, confirm).await,
            refused(CleanupRefusal::ConfirmationRequired)
        );
        assert_eq!(snapshot(&fixture.root), before);
        assert_eq!(fixture.ledger().await, ledger);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_apply_refuses_a_changed_candidate() {
    let fixture = Fixture::new().await;
    let (item, stale) = fixture.add(1, WorktreeKind::Item, false).await;
    fixture.quarantine(&stale).await;
    let preview = fixture.inventory(Some("alpha")).await;
    let id = entry(&preview, &stale.path)
        .candidate_id
        .as_deref()
        .unwrap();
    // A provisional shim registration is already enough to protect a previously idle item.
    fixture
        .write(vec![Write::Process(bosun_store::NewProcess {
            item,
            attempt: 1,
            spawn: 1,
            session_key: "synthetic-session".to_owned(),
            pid: 0,
            pid_started_ms: 0,
            record_path: fixture
                .root
                .with_file_name("shim.json")
                .display()
                .to_string(),
            credential_digest: None,
            started_ms: THEN + 30,
        })])
        .await;
    let before = snapshot(&fixture.root);
    assert_eq!(
        fixture.apply(id, Some(true)).await,
        refused(CleanupRefusal::Protected {
            reason: CleanupReason::Retained
        })
    );
    assert_eq!(snapshot(&fixture.root), before);
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_apply_removes_one_directory_and_refuses_replay() {
    let fixture = Fixture::new().await;
    let (_, selected) = fixture.add(1, WorktreeKind::Item, false).await;
    let (_, other) = fixture.add(2, WorktreeKind::Verdict, false).await;
    fixture.quarantine(&selected).await;
    fixture.quarantine(&other).await;
    let preview = fixture.inventory(Some("alpha")).await;
    let id = entry(&preview, &selected.path)
        .candidate_id
        .as_deref()
        .unwrap();
    let repeated = fixture.inventory(Some("alpha")).await;
    assert_eq!(
        entry(&repeated, &selected.path).candidate_id.as_deref(),
        Some(id)
    );
    assert_ne!(
        entry(&repeated, &other.path).candidate_id.as_deref(),
        Some(id)
    );

    let mut expected = snapshot(&fixture.root);
    assert_eq!(expected.remove(&selected.path), Some(Snapshot::Directory));
    // Concurrent apply requests must consume the same candidate at most once.
    let (first, second) =
        tokio::join!(fixture.apply(id, Some(true)), fixture.apply(id, Some(true)));
    let removed = CleanupApplyOutcome::Removed { recorded: true };
    let replay = refused(CleanupRefusal::CandidateChanged);
    assert!(
        matches!((first, second), pair if pair == (removed, replay) || pair == (replay, removed))
    );
    assert_eq!(snapshot(&fixture.root), expected);
    assert_eq!(
        fixture
            .ledger()
            .await
            .iter()
            .find(|row| Path::new(&row.path) == selected.path)
            .unwrap()
            .state,
        WorktreeState::Removed
    );

    // A later directory at the same name still cannot be selected by the old ID.
    fs::create_dir(&selected.path).unwrap();
    assert_eq!(fixture.apply(id, Some(true)).await, replay);
    assert!(selected.path.is_dir());
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_apply_refuses_a_replacement_a_link_and_dirty_contents() {
    let fixture = Fixture::new().await;
    let (_, replaced) = fixture.add(1, WorktreeKind::Item, false).await;
    let (_, linked) = fixture.add(2, WorktreeKind::Item, false).await;
    let (_, dirty) = fixture.add(3, WorktreeKind::Item, false).await;
    let (_, streamed) = fixture.add(4, WorktreeKind::Item, false).await;
    for tree in [&replaced, &linked, &dirty, &streamed] {
        fixture.quarantine(tree).await;
    }
    let preview = fixture.inventory(Some("alpha")).await;
    let old = fixture.root.with_file_name("old-directory");
    fs::rename(&replaced.path, &old).unwrap();
    fs::create_dir(&replaced.path).unwrap();
    let outside = fixture.root.with_file_name("outside");
    fs::rename(&linked.path, &outside).unwrap();
    fs::write(outside.join("keep.txt"), "outside the root\n").unwrap();
    link_dir(&outside, &linked.path);
    fs::write(dirty.path.join("keep.txt"), "untracked work\n").unwrap();
    let stream = format!("{}:local-work", streamed.path.display());
    fs::write(&stream, "keep the named stream\n").unwrap();

    let paths = [&fixture.root, &old, &outside];
    let before = paths.map(|path| snapshot(path));
    for (path, reason) in [
        (&replaced.path, CleanupRefusal::CandidateChanged),
        (
            &linked.path,
            CleanupRefusal::Protected {
                reason: CleanupReason::OutsideRoot,
            },
        ),
        (
            &dirty.path,
            CleanupRefusal::Protected {
                reason: CleanupReason::Dirty,
            },
        ),
        (
            &streamed.path,
            CleanupRefusal::Protected {
                reason: CleanupReason::Dirty,
            },
        ),
    ] {
        let id = entry(&preview, path).candidate_id.as_deref().unwrap();
        assert_eq!(fixture.apply(id, Some(true)).await, refused(reason));
    }
    assert_eq!(paths.map(|path| snapshot(path)), before);
    assert_eq!(
        fs::read_to_string(stream).unwrap(),
        "keep the named stream\n"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_apply_rechecks_branch_history_and_leases() {
    let fixture = Fixture::new().await;
    let (_, unmerged) = fixture.add(1, WorktreeKind::Item, false).await;
    let (item, leased) = fixture.add(2, WorktreeKind::Item, false).await;
    fixture.quarantine(&unmerged).await;
    fixture.quarantine(&leased).await;
    let preview = fixture.inventory(Some("alpha")).await;

    let tree = git(&fixture.clone, &["rev-parse", "main^{tree}"]);
    let commit = git(
        &fixture.clone,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit-tree",
            &tree,
            "-p",
            &fixture.base,
            "-m",
            "Unmerged work",
        ],
    );
    git(&fixture.clone, &["branch", &unmerged.branch, &commit]);
    fixture
        .world
        .state
        .leases
        .clone()
        .acquire(crate::leases::Request {
            holder: crate::leases::Holder::Item(item),
            names: vec!["rig".to_owned()],
            repo: "alpha".to_owned(),
            identity: "a".to_owned(),
            writer: None,
        })
        .await
        .unwrap();

    let before = snapshot(&fixture.root);
    for (path, reason) in [
        (&unmerged.path, CleanupReason::Unmerged),
        (&leased.path, CleanupReason::Leased),
    ] {
        let id = entry(&preview, path).candidate_id.as_deref().unwrap();
        assert_eq!(
            fixture.apply(id, Some(true)).await,
            refused(CleanupRefusal::Protected { reason })
        );
    }
    assert_eq!(snapshot(&fixture.root), before);
}
