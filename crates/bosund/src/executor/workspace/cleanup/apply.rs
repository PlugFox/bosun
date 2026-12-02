//! One explicitly confirmed empty quarantine. The open handle binds deletion to the object
//! checked at apply time, and Windows refuses to delete it if a file appears in it.

use std::fs::File;
use std::sync::OnceLock;

use bosun_proc::directory::{self, Directory};
use bosun_store::Write;
use sha2::{Digest as _, Sha256};

use super::{
    CleanupApplyOutcome, CleanupApplyParams, CleanupEntry, CleanupRefusal, Dirty, EmptyQuarantine,
    Leased, OutsideRoot, Path, Scan, Served, State, Unresolved, Workspace, WorktreeRow,
    WorktreeState, blocking, bosun_branch, direct, fs, key, matches_marker, missing, now_ms,
    quarantine_history, quarantine_marker_path, read_git_text, reserved_paths, target,
};

use CleanupRefusal::{CandidateChanged, Protected, Unavailable};

pub(super) async fn confirmed(
    state: &State,
    served: &Served,
    params: &CleanupApplyParams,
) -> Result<CleanupApplyOutcome, CleanupRefusal> {
    let (record, proof) = params
        .candidate_id
        .split_once('.')
        .ok_or(CandidateChanged)?;
    if record.len() != 32 || proof.len() != 32 {
        return Err(CandidateChanged);
    }
    let config = served.config_snapshot();
    let repo = config
        .repos
        .get(&params.repo)
        .filter(|repo| repo.identity == served.name)
        .ok_or(CandidateChanged)?;
    let admitted = served.repos.snapshot();
    if !admitted.list.iter().any(|(name, active)| {
        name == &params.repo
            && active.identity == repo.identity
            && active.path == repo.path
            && active.worktree == repo.worktree
    }) {
        return Err(CandidateChanged);
    }
    let workspace = Workspace::of(repo).ok_or(CandidateChanged)?;
    let _claims = state.control.lock_claims(&params.repo).await;
    let registry = served.worktrees(&params.repo);
    let _sweeps = registry.lock.lock().await;
    let reserved = reserved_paths(state, config.clone()).await;
    let (scan, rows) = Scan::snapshot(
        state,
        served,
        &params.repo,
        repo,
        workspace,
        reserved,
        &registry,
    )
    .await
    .map_err(|_| Unavailable)?;
    let id = params.candidate_id.clone();
    let (row, pinned) = blocking(move || prepare(&scan, &rows, &id)).await?;

    // Claims and sweeps are still excluded. Check the live lease set and hold the config and
    // registry in place through the single kernel operation. Nothing runs Git or awaits here.
    served
        .with_cleanup_registry(&config, &params.repo, &registry, || {
            state
                .leases
                .with_cleanup_unleased(&served.name, &row.item, || pinned.remove())
        })
        .ok_or(CandidateChanged)?
        .ok_or(Protected { reason: Leased })?
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::DirectoryNotEmpty => Protected { reason: Dirty },
            _ => Unavailable,
        })?;

    let recorded = served
        .store
        .writer()
        .write(vec![Write::WorktreeFreed {
            path: row.path.clone(),
            at_ms: now_ms(),
        }])
        .await;
    if let Err(error) = &recorded {
        crate::log::log!(
            "bosund: cleanup removed {}, but its ledger could not be updated: {error}",
            row.path
        );
    }
    Ok(CleanupApplyOutcome::Removed {
        recorded: recorded.is_ok(),
    })
}

fn prepare(
    scan: &Scan,
    rows: &[WorktreeRow],
    id: &str,
) -> Result<(WorktreeRow, Pinned), CleanupRefusal> {
    let (record, _) = id.split_once('.').ok_or(CandidateChanged)?;
    let row = rows
        .iter()
        .find(|row| record_id(scan, row).as_deref() == Some(record))
        .ok_or(CandidateChanged)?;
    let path = Path::new(&row.path);
    let root = scan.workspace.root();
    if path.parent().is_none_or(|parent| key(parent) != key(root))
        || scan.reserved(root, false)
        || scan.reserved(path, true)
    {
        return Err(Protected {
            reason: OutsideRoot,
        });
    }
    let ledger = scan.ledger(rows);
    if ledger.get(&key(path)) != Some(&row) || !unique_path(rows, path) || !bosun_branch(row) {
        return Err(CandidateChanged);
    }
    // Mutant (`mutant_night_cleanup_apply_uses_preview`): trust activity at preview time.
    if !bosun_mutant::mutant!("mutant_night_cleanup_apply_uses_preview")
        && let Some(reason) = scan.protection(row)
    {
        return Err(Protected { reason });
    }

    let mut problems = Vec::new();
    let git = scan
        .read_clone(&mut problems)
        .ok_or(Protected { reason: Unresolved })?;
    if scan
        .admins(&git, &ledger, &mut problems)
        .contains_key(&key(path))
        || !problems.is_empty()
        || !no_recorded_admin(scan, row)
    {
        return Err(Protected { reason: Unresolved });
    }
    let (pinned, observed) = Pinned::observe(scan, row, path, true, record)?;
    // Mutant (`mutant_run_repo_cleanup_accepts_stale_preview`): accept a new object at the old path.
    if observed != id && !bosun_mutant::mutant!("mutant_run_repo_cleanup_accepts_stale_preview") {
        return Err(CandidateChanged);
    }
    quarantine_history(&git, row, target(&scan.repo).as_deref())
        .map_err(|reason| Protected { reason })?;
    Ok((row.clone(), pinned))
}

pub(super) fn with_preview(
    scan: &Scan,
    rows: &[WorktreeRow],
    row: Option<&WorktreeRow>,
    path: &Path,
    mut entry: CleanupEntry,
) -> CleanupEntry {
    entry.candidate_id = row
        .filter(|row| {
            entry.reason == EmptyQuarantine
                && key(path) == key(Path::new(&row.path))
                && unique_path(rows, path)
                && no_recorded_admin(scan, row)
        })
        .and_then(|row| {
            let record = record_id(scan, row)?;
            Pinned::observe(scan, row, path, false, &record)
                .ok()
                .map(|(_, id)| id)
        });
    entry
}

fn unique_path(rows: &[WorktreeRow], path: &Path) -> bool {
    let path = key(path);
    rows.iter()
        .filter(|row| key(Path::new(&row.path)) == path)
        .take(2)
        .count()
        == 1
}

fn no_recorded_admin(scan: &Scan, row: &WorktreeRow) -> bool {
    row.admin.as_ref().is_none_or(|admin| {
        let admin = Path::new(admin);
        let worktrees = scan.workspace.clone_path().join("worktrees");
        admin
            .parent()
            .is_some_and(|parent| key(parent) == key(&worktrees))
            && missing(admin)
    })
}

fn record_id(scan: &Scan, row: &WorktreeRow) -> Option<String> {
    if row.state != WorktreeState::Quarantined {
        return None;
    }
    let record = serde_json::to_vec(&(
        &scan.repo.identity,
        &scan.name,
        &scan.repo.key,
        scan.workspace.root().to_str()?,
        &row.path,
        row.item.to_string(),
        &row.admin,
        &row.branch,
        &row.base_sha,
        row.kind.as_str(),
        row.created_ms,
        row.ended_ms?,
    ))
    .ok()?;
    Some(short_hash(Sha256::new().chain_update(record)))
}

fn short_hash(hash: Sha256) -> String {
    let prefix = hash.finalize()[..16]
        .try_into()
        .expect("SHA-256 has 32 bytes");
    format!("{:032x}", u128::from_be_bytes(prefix))
}

struct Pinned {
    directory: Directory,
    // Keep the provenance marker pinned until after removal closes the directory handle.
    _marker: File,
}

impl Pinned {
    fn observe(
        scan: &Scan,
        row: &WorktreeRow,
        path: &Path,
        delete: bool,
        record: &str,
    ) -> Result<(Self, String), CleanupRefusal> {
        // A process-local key proves this observation was issued by inventory. The same
        // unchanged candidate gets the same ID until the daemon restarts.
        static PREVIEW_KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();
        let secret = PREVIEW_KEY
            .get_or_init(|| {
                let mut secret = [0; 32];
                getrandom::fill(&mut secret).ok().map(|()| secret)
            })
            .as_ref()
            .ok_or(Unavailable)?;

        match direct(scan.workspace.root(), path) {
            Ok(Some(meta)) if meta.is_dir() => {}
            Err(reason) => return Err(Protected { reason }),
            _ => return Err(CandidateChanged),
        }
        let directory = Directory::open(path, delete).map_err(|_| Unavailable)?;
        let marker = directory::open_plain_file(&quarantine_marker_path(path))
            .map_err(|_| Protected { reason: Unresolved })?;
        let text = read_git_text(&marker)
            .filter(|text| matches_marker(text, row))
            .ok_or(Protected { reason: Unresolved })?;
        let [root_id, dir_id] = directory.identities().map_err(|_| Unavailable)?;
        let marker_id = directory::identity(&marker).map_err(|_| Unavailable)?;
        match fs::read_dir(path).map(|mut entries| entries.next()) {
            Ok(None) => {}
            Ok(Some(Ok(_))) => return Err(Protected { reason: Dirty }),
            _ => return Err(Unavailable),
        }
        if directory.has_data_streams().map_err(|_| Unavailable)? {
            return Err(Protected { reason: Dirty });
        }
        let proof = short_hash(
            Sha256::new()
                .chain_update(record)
                .chain_update(root_id)
                .chain_update(dir_id)
                .chain_update(marker_id)
                .chain_update(Sha256::digest(text))
                .chain_update(secret),
        );
        Ok((
            Self {
                directory,
                _marker: marker,
            },
            format!("{record}.{proof}"),
        ))
    }

    fn remove(self) -> std::io::Result<()> {
        self.directory.remove_empty()
    }
}
