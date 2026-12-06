//! Selective cleanup of workspace leftovers. The inventory uses the ownership ledger, the
//! running loop's registry and Git metadata inside the configured workspace.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CleanupApplyOutcome, CleanupApplyParams, CleanupEntry, CleanupInventory, CleanupKind as Kind,
    CleanupParams, CleanupReason, CleanupRefusal,
};
use bosun_config::{Config, Repo};
use bosun_core::{ItemId, PathStyle, State as ItemState, canonical_path};
use bosun_git::{Git, worktree};
use bosun_store::{StoredItem, WorktreeKind, WorktreeRow, WorktreeState};

use super::super::{blocking, now_ms, of_repo};
use super::{CLONE, Registry, Workspace};
use crate::api::failed;
use crate::state::{Served, State};

#[cfg(windows)]
mod apply;

use CleanupReason::{
    Active, CleanMerged, Dirty, EmptyQuarantine, Leased, OutsideRoot, Retained, StaleAdmin,
    Unmerged, Unresolved,
};

pub(crate) async fn inventory(
    state: &State,
    params: &CleanupParams,
) -> Result<CleanupInventory, ErrorObject> {
    let served = state.identity(&params.identity)?;
    let repos = served.repos.snapshot();
    if let Some(name) = &params.repo
        && !repos
            .list
            .iter()
            .any(|(n, repo)| n == name && repo.identity == served.name)
    {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!("identity {} has no repository named {name:?}", served.name),
        ));
    }
    let reserved = reserved_paths(state, served.config_snapshot()).await;
    let mut entries = Vec::new();
    for (name, repo) in &repos.list {
        if repo.identity != served.name || params.repo.as_ref().is_some_and(|n| n != name) {
            continue;
        }
        let Some(workspace) = Workspace::of(repo) else {
            continue;
        };
        let registry = served.worktrees(name);
        let sweeps = registry.lock.lock().await;
        let (scan, rows) = Scan::snapshot(
            state,
            served,
            name,
            repo,
            workspace,
            reserved.clone(),
            &registry,
        )
        .await
        .map_err(failed)?;
        // The ledger and live registry are read together. Filesystem inspection is advisory
        // and can take longer, so it does not hold up claims or recovery.
        drop(sweeps);
        let mut report = blocking(move || scan.run(&rows)).await.map_err(failed)?;
        entries.append(&mut report);
    }
    entries.sort_by(|a, b| (&a.repo, &a.path).cmp(&(&b.repo, &b.path)));
    Ok(CleanupInventory {
        identity: served.name.clone(),
        apply_supported: cfg!(windows),
        entries,
    })
}

#[cfg_attr(
    not(windows),
    allow(
        clippy::unused_async,
        reason = "the cleanup RPC shares the Windows async entry point"
    )
)]
pub(crate) async fn apply(
    state: &State,
    params: &CleanupApplyParams,
) -> Result<CleanupApplyOutcome, ErrorObject> {
    let served = state.identity(&params.identity)?;
    // Mutant (`mutant_night_cleanup_apply_defaults_to_delete`): selection alone confirms apply.
    if !params.confirm && !bosun_mutant::mutant!("mutant_night_cleanup_apply_defaults_to_delete") {
        return Ok(CleanupApplyOutcome::Refused {
            reason: CleanupRefusal::ConfirmationRequired,
        });
    }
    #[cfg(windows)]
    return Ok(apply::confirmed(state, served, params)
        .await
        .unwrap_or_else(|reason| CleanupApplyOutcome::Refused { reason }));
    #[cfg(not(windows))]
    {
        let _ = served;
        Ok(CleanupApplyOutcome::Refused {
            reason: CleanupRefusal::UnsupportedPlatform,
        })
    }
}

async fn reserved_paths(state: &State, configured: Arc<Config>) -> Vec<Reservation> {
    // A repository can be draining after removal or waiting for a reload to admit it.
    let served_repos: Vec<_> = state
        .identities
        .values()
        .map(|identity| identity.repos.snapshot())
        .collect();
    blocking(move || {
        reservations(
            configured.repos.iter().chain(
                served_repos
                    .iter()
                    .flat_map(|snapshot| snapshot.list.iter().map(|(name, repo)| (name, repo))),
            ),
        )
    })
    .await
}

/// Normalizes the two Windows spellings Git and the filesystem use, and resolves lexical
/// components of Git's relative pointers without touching their targets.
fn key(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(part),
        }
    }
    PathBuf::from(canonical_path(
        &normalized.to_string_lossy(),
        PathStyle::host(),
    ))
}

fn reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

/// The lexical parent has already been checked. Resolve only this entry, and return before
/// reading the contents of any directory whose canonical parent differs.
fn direct(parent: &Path, path: &Path) -> Result<Option<Metadata>, CleanupReason> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Unresolved),
    };
    let real = path.canonicalize().map_err(|_| Unresolved)?;
    let outside = real.parent().is_none_or(|p| key(p) != key(parent));
    // Mutant (`mutant_night_cleanup_skips_boundary`): a redirected entry is inspected
    // even when its actual parent lies outside the workspace.
    if outside {
        if bosun_mutant::mutant!("mutant_night_cleanup_skips_boundary") {
            return fs::metadata(path).map(Some).map_err(|_| Unresolved);
        }
        return Err(OutsideRoot);
    }
    if reparse(&meta) || key(&real) != key(path) {
        return Err(Unresolved);
    }
    Ok(Some(meta))
}

#[derive(Clone)]
struct Reservation {
    /// Worktree roots may be inspected only by this particular repository.
    workspace: Option<(String, String, PathBuf)>,
    paths: Vec<PathBuf>,
}

fn reservations<'a>(repos: impl Iterator<Item = (&'a String, &'a Repo)>) -> Vec<Reservation> {
    let mut roots = Vec::new();
    for (name, repo) in repos {
        let mut add = |path: &Path, workspace| {
            let mut paths = vec![key(path)];
            if let Ok(real) = path.canonicalize() {
                paths.push(key(&real));
            }
            roots.push(Reservation { workspace, paths });
        };
        add(&repo.path, None);
        if let Some(worktree) = &repo.worktree {
            add(
                &worktree.root,
                Some((name.clone(), repo.identity.clone(), key(&worktree.root))),
            );
            if let Some(build) = &worktree.shared_build {
                add(&build.dir, None);
            }
        }
    }
    roots
}

struct Scan {
    name: String,
    repo: Repo,
    workspace: Workspace,
    reserved: Vec<Reservation>,
    items: BTreeMap<ItemId, StoredItem>,
    open: BTreeSet<PathBuf>,
    children: BTreeSet<ItemId>,
    leased: BTreeSet<ItemId>,
    now: i64,
}

impl Scan {
    async fn snapshot(
        state: &State,
        served: &Served,
        name: &str,
        repo: &Repo,
        workspace: Workspace,
        reserved: Vec<Reservation>,
        registry: &Registry,
    ) -> Result<(Self, Vec<WorktreeRow>), bosun_store::Error> {
        let reader = served.store.reader();
        let items = reader
            .items(false)
            .await?
            .into_iter()
            .map(|item| (item.item.id.clone(), item))
            .collect();
        let rows = reader.worktree_ledger().await?;
        let mut children: BTreeSet<_> = reader
            .processes()
            .await?
            .into_iter()
            .map(|process| process.item)
            .collect();
        children.extend(reader.children().await?.into_iter().map(|child| child.item));
        Ok((
            Self {
                name: name.to_owned(),
                repo: repo.clone(),
                workspace,
                reserved,
                items,
                open: registry.open_paths().iter().map(|p| key(p)).collect(),
                children,
                leased: state.leases.cleanup_items(&served.name),
                now: now_ms(),
            },
            rows,
        ))
    }

    fn ledger<'a>(&self, rows: &'a [WorktreeRow]) -> BTreeMap<PathBuf, &'a WorktreeRow> {
        let root = key(self.workspace.root());
        rows.iter()
            .filter_map(|row| {
                let path = key(Path::new(&row.path));
                let owner = self.items.get(&row.item)?;
                (path.parent() == Some(root.as_path()) && of_repo(owner, &self.name, &self.repo))
                    .then_some((path, row))
            })
            .collect()
    }

    fn reserved(&self, path: &Path, contains: bool) -> bool {
        let path = key(path);
        let root = key(self.workspace.root());
        self.reserved.iter().any(|reservation| {
            if reservation
                .workspace
                .as_ref()
                .is_some_and(|(name, identity, reserved)| {
                    *name == self.name && *identity == self.repo.identity && *reserved == root
                })
            {
                return false;
            }
            reservation
                .paths
                .iter()
                .any(|other| path.starts_with(other) || (contains && other.starts_with(&path)))
        })
    }

    fn entry(
        &self,
        path: &Path,
        kind: Kind,
        row: Option<&WorktreeRow>,
        meta: Option<&Metadata>,
        reason: CleanupReason,
    ) -> CleanupEntry {
        let since = row
            .map(|row| row.ended_ms.unwrap_or(row.created_ms))
            .or_else(|| {
                let age = meta?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
                i64::try_from(age.as_millis()).ok()
            });
        CleanupEntry {
            repo: self.name.clone(),
            path: path.to_string_lossy().into_owned(),
            kind,
            age_ms: since.map(|since| self.now.saturating_sub(since).max(0).cast_unsigned()),
            bytes: row
                .filter(|_| kind != Kind::GitAdmin)
                .and_then(|row| row.bytes),
            protected: reason.protected(),
            reason,
            candidate_id: None,
        }
    }

    fn protection(&self, row: &WorktreeRow) -> Option<CleanupReason> {
        let owner = self.items.get(&row.item)?;
        // Mutant (`mutant_night_cleanup_ignores_active`): an active item or open path
        // is treated as idle.
        if !bosun_mutant::mutant!("mutant_night_cleanup_ignores_active")
            && (owner.item.state.is_active() || self.open.contains(&key(Path::new(&row.path))))
        {
            return Some(Active);
        }
        if self.leased.contains(&row.item) {
            return Some(Leased);
        }
        if matches!(owner.item.state, ItemState::NeedsYou(_))
            || row.child.is_some()
            || self.children.contains(&row.item)
        {
            return Some(Retained);
        }
        None
    }

    fn run(&self, rows: &[WorktreeRow]) -> io::Result<Vec<CleanupEntry>> {
        let root = self.workspace.root();
        if self.reserved(root, false) {
            return Ok(Vec::new());
        }
        let meta = match fs::symlink_metadata(root) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => {
                return Ok(vec![self.entry(
                    root,
                    Kind::Directory,
                    None,
                    None,
                    Unresolved,
                )]);
            }
        };
        if !meta.is_dir()
            || reparse(&meta)
            || !root
                .canonicalize()
                .is_ok_and(|real| key(&real) == key(root))
        {
            return Ok(vec![self.entry(
                root,
                Kind::Directory,
                None,
                Some(&meta),
                Unresolved,
            )]);
        }
        let ledger = self.ledger(rows);
        let mut report = Vec::new();
        let git = self.read_clone(&mut report);
        let admins = git
            .as_ref()
            .map_or_else(BTreeMap::new, |git| self.admins(git, &ledger, &mut report));
        #[cfg(windows)]
        let admins_resolved = report.is_empty();
        let target = git.as_ref().and_then(|_| target(&self.repo));
        for child in fs::read_dir(root)? {
            let child = child?;
            let path = child.path();
            if child.file_name() == CLONE || self.reserved(&path, true) {
                continue;
            }
            let row = ledger.get(&key(&path)).copied();
            let kind = row.map_or(Kind::Directory, |row| match (row.state, row.kind) {
                (WorktreeState::Quarantined, _) => Kind::QuarantinedDirectory,
                (_, WorktreeKind::Verdict) => Kind::VerdictCheckout,
                _ => Kind::Worktree,
            });
            let (meta, reason) = match direct(root, &path) {
                Ok(Some(meta)) if meta.is_dir() || row.is_some() => {
                    let admin =
                        admins
                            .get(&key(&path))
                            .and_then(|admins| match admins.as_slice() {
                                [admin] => Some(admin.as_path()),
                                _ => None,
                            });
                    let reason = self.checkout(&path, row, git.as_ref(), admin, target.as_deref());
                    (Some(meta), reason)
                }
                Ok(_) => continue,
                Err(reason) => (None, reason),
            };
            let entry = self.entry(&path, kind, row, meta.as_ref(), reason);
            #[cfg(windows)]
            let entry =
                apply::with_preview(self, rows, row.filter(|_| admins_resolved), &path, entry);
            report.push(entry);
        }
        for (checkout, paths) in admins {
            let row = ledger[&checkout];
            let checkout = root.join(Path::new(&row.path).file_name().unwrap_or_default());
            let present = direct(root, &checkout);
            if matches!(present, Ok(Some(_)))
                && paths.len() == 1
                && points_to_admin(&checkout, &paths[0])
            {
                continue;
            }
            for path in &paths {
                let reason =
                    self.protection(row)
                        .unwrap_or_else(|| match (&present, git.as_ref()) {
                            (Ok(None), Some(git)) if paths.len() == 1 => {
                                stale_admin(git, path, row, target.as_deref())
                            }
                            (Err(reason), _) => *reason,
                            _ => Unresolved,
                        });
                report.push(self.entry(path, Kind::GitAdmin, Some(row), None, reason));
            }
        }
        Ok(report)
    }

    fn read_clone(&self, report: &mut Vec<CleanupEntry>) -> Option<Git> {
        let path = self.workspace.clone_path();
        if self.reserved(&path, true) {
            return None;
        }
        let reason = match direct(self.workspace.root(), &path) {
            Ok(Some(meta)) if meta.is_dir() && clone_metadata(&path) => {
                if let Ok(git) = self.workspace.read_clone(&path) {
                    return Some(git);
                }
                Unresolved
            }
            Ok(None) => return None,
            Ok(Some(_)) => Unresolved,
            Err(reason) => reason,
        };
        report.push(self.entry(&path, Kind::Directory, None, None, reason));
        None
    }

    fn admins(
        &self,
        git: &Git,
        ledger: &BTreeMap<PathBuf, &WorktreeRow>,
        report: &mut Vec<CleanupEntry>,
    ) -> BTreeMap<PathBuf, Vec<PathBuf>> {
        let root = git.repo().join("worktrees");
        let mut found = BTreeMap::<_, Vec<_>>::new();
        let checked = direct(git.repo(), &root).and_then(|meta| match meta {
            Some(meta) if meta.is_dir() => fs::read_dir(&root).map(Some).map_err(|_| Unresolved),
            Some(_) => Err(Unresolved),
            None => Ok(None),
        });
        let list = match checked {
            Ok(Some(list)) => list,
            Ok(None) => return found,
            Err(reason) => {
                report.push(self.entry(&root, Kind::GitAdmin, None, None, reason));
                return found;
            }
        };
        for child in list {
            let Ok(child) = child else {
                report.push(self.entry(&root, Kind::GitAdmin, None, None, Unresolved));
                break;
            };
            let path = child.path();
            let candidate = direct(&root, &path).and_then(|meta| {
                meta.filter(Metadata::is_dir).ok_or(Unresolved)?;
                let dot_git = pointer(&path, "gitdir").ok_or(Unresolved)?;
                let dot_git = key(&dot_git);
                if dot_git.file_name().is_none_or(|name| name != ".git") {
                    return Err(Unresolved);
                }
                let checkout = dot_git.parent().ok_or(Unresolved)?;
                if self.reserved(checkout, true) {
                    return Ok(None);
                }
                let row = ledger.get(checkout).ok_or(Unresolved)?;
                if row
                    .admin
                    .as_ref()
                    .is_some_and(|admin| key(Path::new(admin)) != key(&path))
                {
                    return Err(Unresolved);
                }
                let common = pointer(&path, "commondir").ok_or(Unresolved)?;
                if !points_to(&common, git.repo()) {
                    return Err(Unresolved);
                }
                Ok(Some(checkout.to_owned()))
            });
            match candidate {
                Ok(Some(checkout)) => found.entry(checkout).or_default().push(path),
                Ok(None) => {}
                Err(reason) => {
                    let meta = fs::symlink_metadata(&path).ok().filter(|m| !reparse(m));
                    report.push(self.entry(&path, Kind::GitAdmin, None, meta.as_ref(), reason));
                }
            }
        }
        found
    }

    fn checkout(
        &self,
        path: &Path,
        row: Option<&WorktreeRow>,
        git: Option<&Git>,
        admin: Option<&Path>,
        target: Option<&str>,
    ) -> CleanupReason {
        let Some(row) = row else { return Unresolved };
        if let Some(reason) = self.protection(row) {
            return reason;
        }
        let Some(git) = git else { return Unresolved };
        if row.state == WorktreeState::Removed || !bosun_branch(row) {
            return Unresolved;
        }
        if let Some(admin) = admin {
            if !points_to_admin(path, admin) {
                return Unresolved;
            }
            let head = match admin_head(git, admin, row) {
                Ok(head) => head,
                Err(reason) => return reason,
            };
            if let Err(reason) = clean_checkout(path) {
                return reason;
            }
            return merged(git, &head, target).err().unwrap_or(CleanMerged);
        }
        if row.state != WorktreeState::Quarantined || !quarantine_marker(path, row) {
            return Unresolved;
        }
        match fs::read_dir(path).map(|mut files| files.next()) {
            Ok(None) => {}
            Ok(Some(Ok(_))) => return Dirty,
            _ => return Unresolved,
        }
        quarantine_history(git, row, target)
            .err()
            .unwrap_or(EmptyQuarantine)
    }
}

fn quarantine_history(
    git: &Git,
    row: &WorktreeRow,
    target: Option<&str>,
) -> Result<(), CleanupReason> {
    let branch = format!("refs/heads/{}", row.branch);
    let refs = git_text(
        git,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "--",
            &branch,
        ],
    )
    .map_err(|_| Unresolved)?;
    let head = refs
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find_map(|(name, oid)| (name == branch).then_some(oid))
        .unwrap_or(&row.base_sha);
    merged(git, head, target)
}

fn plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !reparse(&meta))
}

fn read_git_file(path: &Path) -> Option<String> {
    if !plain_file(path) {
        return None;
    }
    read_git_text(fs::File::open(path).ok()?)
}

fn read_git_text(file: impl io::Read) -> Option<String> {
    const LIMIT: u64 = 16 * 1024;
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= LIMIT && text.ends_with('\n'))
        .then(|| text.trim_end_matches(['\r', '\n']).to_owned())
}

fn clone_metadata(path: &Path) -> bool {
    // Refuse redirections in the clone's metadata and object stores before running Git.
    let objects = path.join("objects");
    let refs = path.join("refs");
    let info = objects.join("info");
    let heads = refs.join("heads");
    let directory = |parent: &Path, name| {
        direct(parent, &parent.join(name)).is_ok_and(|m| m.is_none_or(|m| m.is_dir()))
    };
    ["HEAD", "config"]
        .iter()
        .all(|file| plain_file(&path.join(file)))
        && ["objects", "refs"]
            .iter()
            .all(|dir| direct(path, &path.join(dir)).is_ok_and(|m| m.is_some_and(|m| m.is_dir())))
        && directory(&objects, "info")
        && directory(&objects, "pack")
        && directory(&refs, "heads")
        && directory(&heads, "bosun")
        && ["alternates", "http-alternates"]
            .iter()
            .all(|name| missing(&info.join(name)))
        && ["packed-refs", "shallow"].iter().all(|name| {
            let file = path.join(name);
            missing(&file) || plain_file(&file)
        })
}

fn missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn points_to_admin(checkout: &Path, admin: &Path) -> bool {
    read_git_file(&checkout.join(".git"))
        .and_then(|text| {
            text.strip_prefix("gitdir: ")
                .and_then(|dir| git_path(checkout, dir))
        })
        .is_some_and(|path| points_to(&path, admin))
}

fn pointer(admin: &Path, file: &str) -> Option<PathBuf> {
    git_path(admin, &read_git_file(&admin.join(file))?)
}

fn git_path(base: &Path, pointer: &str) -> Option<PathBuf> {
    let path = Path::new(pointer);
    // Git's relative links use leading ".." components. An embedded ".." could name
    // something completely different through a junction or symlink.
    if path
        .components()
        .skip_while(|part| matches!(part, Component::CurDir | Component::ParentDir))
        .any(|part| part == Component::ParentDir)
    {
        return None;
    }
    Some(base.join(path))
}

fn points_to(path: &Path, target: &Path) -> bool {
    key(path) == key(target)
        && path
            .canonicalize()
            .is_ok_and(|real| key(&real) == key(target))
}

fn bosun_branch(row: &WorktreeRow) -> bool {
    row.branch
        .strip_prefix(worktree::BRANCH_PREFIX)
        .is_some_and(|name| {
            Path::new(&row.path)
                .file_name()
                .is_some_and(|file| file == name)
        })
}

fn admin_head(git: &Git, admin: &Path, row: &WorktreeRow) -> Result<String, CleanupReason> {
    for name in [
        "locked",
        "index.lock",
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_START",
    ] {
        match fs::symlink_metadata(admin.join(name)) {
            Ok(_) => return Err(Retained),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(Unresolved),
        }
    }
    let branch = format!("refs/heads/{}", row.branch);
    if !plain_file(&admin.join("index"))
        || !missing(&admin.join("config.worktree"))
        || read_git_file(&admin.join("HEAD"))
            .as_deref()
            .and_then(|s| s.strip_prefix("ref: "))
            != Some(&branch)
    {
        return Err(Unresolved);
    }
    git_text(git, &["rev-parse", "--verify", "--end-of-options", &branch]).map_err(|_| Unresolved)
}

fn stale_admin(git: &Git, admin: &Path, row: &WorktreeRow, target: Option<&str>) -> CleanupReason {
    if !bosun_branch(row) {
        return Unresolved;
    }
    let head = match admin_head(git, admin, row) {
        Ok(head) if is_oid(&head) => head,
        Ok(_) => return Unresolved,
        Err(reason) => return reason,
    };
    let diff = git_command(git, &["diff-index", "--cached", "--quiet", &head, "--"])
        .env("GIT_INDEX_FILE", admin.join("index"))
        .output();
    match diff.ok().and_then(|out| out.status.code()) {
        Some(0) => merged(git, &head, target).err().unwrap_or(StaleAdmin),
        Some(1) => Dirty,
        _ => Unresolved,
    }
}

/// Verify the shape using the index and a shallow listing of each tracked directory. An
/// unexpected entry is dirty, including ignored files, and we never descend into it.
fn clean_checkout(path: &Path) -> Result<(), CleanupReason> {
    let git = Git::new(path).for_checkout().map_err(|_| Unresolved)?;
    let index = git_text(&git, &["ls-files", "-v", "--stage", "-z"]).map_err(|_| Unresolved)?;
    let mut dirs = BTreeMap::<PathBuf, BTreeSet<OsString>>::new();
    dirs.entry(PathBuf::new()).or_default();
    for entry in index.split_terminator('\0') {
        let (record, file) = entry.split_once('\t').ok_or(Unresolved)?;
        if !record.starts_with("H ") || !record.ends_with(" 0") {
            return Err(Unresolved);
        }
        let file = Path::new(file);
        if file
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(Unresolved);
        }
        for part in file
            .ancestors()
            .take_while(|part| !part.as_os_str().is_empty())
        {
            dirs.entry(part.parent().ok_or(Unresolved)?.to_owned())
                .or_default()
                .insert(part.file_name().ok_or(Unresolved)?.to_owned());
        }
    }
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let expected = &dirs[&dir];
        for entry in fs::read_dir(path.join(&dir)).map_err(|_| Unresolved)? {
            let entry = entry.map_err(|_| Unresolved)?;
            let name = entry.file_name();
            if dir.as_os_str().is_empty() && name == ".git" {
                continue;
            }
            if !expected.contains(&name) {
                return Err(Dirty);
            }
            let relative = dir.join(name);
            let meta = direct(&path.join(&dir), &entry.path())?.ok_or(Unresolved)?;
            if meta.is_dir() && dirs.contains_key(&relative) {
                pending.push(relative);
            } else if !meta.is_file() || dirs.contains_key(&relative) {
                return Err(Dirty);
            }
        }
    }
    let status = git_text(
        &git,
        &[
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--no-renames",
            "--no-ahead-behind",
        ],
    )
    .map_err(|_| Unresolved)?;
    if status.is_empty() {
        Ok(())
    } else {
        Err(Dirty)
    }
}

fn quarantine_marker_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(worktree::QUARANTINE_SUFFIX);
    path.with_file_name(name)
}

fn quarantine_marker(path: &Path, row: &WorktreeRow) -> bool {
    read_git_file(&quarantine_marker_path(path)).is_some_and(|text| matches_marker(&text, row))
}

fn matches_marker(text: &str, row: &WorktreeRow) -> bool {
    text.starts_with("This worktree could not be removed and is quarantined:")
        && text
            .lines()
            .any(|line| line.strip_prefix("branch: ") == Some(&row.branch))
        && text
            .lines()
            .any(|line| line.strip_prefix("base: ") == Some(&row.base_sha))
}

/// Resolve the configured user's target ref without listing its checkout or fetching.
fn target(repo: &Repo) -> Option<String> {
    let git = Git::new(&repo.path);
    let top = git_text(&git, &["rev-parse", "--show-toplevel"]).ok()?;
    if key(Path::new(&top)) != key(&repo.path)
        && !repo
            .path
            .canonicalize()
            .is_ok_and(|real| key(&real) == key(Path::new(&top)))
    {
        return None;
    }
    let target = match &repo.landing.target {
        Some(branch) => format!("refs/heads/{branch}"),
        None => git_text(&git, &["symbolic-ref", "--quiet", "HEAD"]).ok()?,
    };
    let oid = git_text(
        &git,
        &["rev-parse", "--verify", "--end-of-options", &target],
    )
    .ok()?;
    is_oid(&oid).then_some(oid)
}

fn is_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn merged(git: &Git, head: &str, target: Option<&str>) -> Result<(), CleanupReason> {
    let target = target.filter(|_| is_oid(head)).ok_or(Unresolved)?;
    match git_text(
        git,
        &[
            "merge-base",
            "--is-ancestor",
            "--end-of-options",
            head,
            target,
        ],
    ) {
        Ok(_) => Ok(()),
        Err(Some(1)) => Err(Unmerged),
        Err(_) => Err(Unresolved),
    }
}

fn git_command(git: &Git, args: &[&str]) -> std::process::Command {
    let mut command = git.command_with_args(args);
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    command
}

fn git_text(git: &Git, args: &[&str]) -> Result<String, Option<i32>> {
    let out = git_command(git, args).output().map_err(|_| None)?;
    if !out.status.success() {
        return Err(out.status.code());
    }
    if args.first() == Some(&"for-each-ref") && !out.stderr.is_empty() {
        return Err(None);
    }
    String::from_utf8(out.stdout)
        .map(|text| text.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| None)
}

#[cfg(test)]
pub(crate) mod tests;
