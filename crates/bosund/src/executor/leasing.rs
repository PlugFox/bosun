//! The leases and the guards (#8, #59): the resource names a card's needs name, the holds on
//! them, and the guards of the preconditions.

use super::{BTreeSet, Claimed, ItemId, Repo, Shared, Signal, git, verdict, watch};

/// The resource names the lint of `repo`'s cards admits in `needs` (#8): `configured` (the
/// lease manager's, read at daemon start) in worktree mode; none without
/// `repo.<name>.worktree` (E19), where a card that needs anything is refused as in stage 1.
pub(crate) fn lint_resources(repo: &Repo, configured: &BTreeSet<String>) -> BTreeSet<String> {
    if repo.worktree.is_some() {
        configured.clone()
    } else {
        BTreeSet::new()
    }
}

/// What the item of `claimed` leases (#8): its snapshot's `needs`, plus the shared build's
/// resource when `repo` has `worktree.shared_build` (E1). Nothing outside worktree mode (E19).
pub(crate) fn lease_names(claimed: &Claimed, repo: &Repo) -> Vec<String> {
    if claimed.worktree.is_none() {
        return Vec::new();
    }
    lease_names_of(&claimed.snapshot, repo)
}

/// What an item with `snapshot` leases in worktree mode (#8): its `needs`, plus the shared
/// build's resource when `repo` has `worktree.shared_build` (E1); sorted, without duplicates.
pub(crate) fn lease_names_of(snapshot: &bosun_queue::Snapshot, repo: &Repo) -> Vec<String> {
    lease_names_for(&snapshot.contract.needs, repo)
}

/// What an item whose contract `needs` these leases in worktree mode (#8): `needs`, plus the
/// shared build's resource when `repo` has `worktree.shared_build` (E1); sorted, without
/// duplicates.
pub(crate) fn lease_names_for(needs: &[String], repo: &Repo) -> Vec<String> {
    let mut names = needs.to_vec();
    if let Some(build) = repo.worktree.as_ref().and_then(|w| w.shared_build.as_ref()) {
        names.push(build.resource.clone());
    }
    names.sort();
    names.dedup();
    names
}

/// What the probes before the claim of a card whose contract `needs` these are of (#8): what it
/// would lease ([`lease_names_for`]); nothing outside worktree mode (E19).
pub(crate) fn probe_names(needs: &[String], repo: &Repo) -> Vec<String> {
    if repo.worktree.is_none() {
        return Vec::new();
    }
    lease_names_for(needs, repo)
}

/// Holds the leases of `item` (#8) before one of its processes starts: resolves at once when
/// it needs nothing or holds them already, else when they are granted. `Err(None)`: killed
/// while waiting, its request withdrawn; `Err(Some(_))`: the request was refused.
pub(crate) async fn hold_leases(
    shared: &Shared,
    repo: &Repo,
    claimed: &Claimed,
    item: &ItemId,
    kill: &mut watch::Receiver<Signal>,
) -> Result<(), Option<String>> {
    hold_names(shared, repo, lease_names(claimed, repo), item, kill).await
}

/// Holds `names` for `item` (#8), as [`hold_leases`] does: at once when `names` is empty (the
/// manager is not asked) or `item` holds exactly them already; `Err(None)` when killed while
/// waiting (the request withdrawn); `Err(Some(_))` when refused.
pub(crate) async fn hold_names(
    shared: &Shared,
    repo: &Repo,
    names: Vec<String>,
    item: &ItemId,
    kill: &mut watch::Receiver<Signal>,
) -> Result<(), Option<String>> {
    if names.is_empty() {
        return Ok(());
    }
    let request = crate::leases::Request {
        holder: crate::leases::Holder::Item(item.clone()),
        names,
        repo: shared.options.repo.clone(),
        identity: repo.identity.clone(),
        writer: Some(shared.deps.writer.clone()),
    };
    tokio::select! {
        held = shared.deps.leases.acquire(request) => held.map_err(Some),
        () = verdict::killed(kill) => Err(None),
    }
}

/// The guards of #59 that send an item to Needs you before its verdict, each with what it
/// found: protected paths the item's commits touched that its snapshot does not allow, new
/// ignored files outside the build directories since `ignored` (before the attempt's first
/// session), and changes to git's own configuration since the claim. Empty when none refuses.
pub(super) fn guards(
    repo: &Repo,
    claimed: &Claimed,
    ignored: &bosun_git::Ignored,
) -> Result<Vec<(bosun_core::Guard, bosun_git::Refusal)>, bosun_git::Error> {
    use bosun_core::Guard;
    use bosun_git::Refusal;

    if bosun_mutant::mutant!("mutant_loop_skip_guards") {
        // Mutant: the loop skips the guards of #59 and goes on to the preconditions.
        return Ok(Vec::new());
    }
    let git = bosun_git::Git::new(&claimed.workdir);
    // Worktree mode: the item's own commits, not those that came in from the target (#8).
    let base = match &claimed.worktree {
        Some(wt) => git::item_base(&git, &claimed.base, &wt.base_ref)?,
        None => claimed.base.clone(),
    };
    let mut refusals = bosun_git::protected(
        &git,
        &base,
        |path| repo.policy.protects(path),
        &claimed.snapshot.contract.allow_protected,
    )?;
    refusals.extend(bosun_git::ignored(&git, ignored, &repo.build_dirs)?);
    refusals.extend(bosun_git::config(&git, &claimed.git_config)?);
    Ok(refusals
        .into_iter()
        .map(|refusal| {
            let guard = match &refusal {
                Refusal::Protected { .. } => Guard::ProtectedPath,
                Refusal::NewIgnored { .. } => Guard::IgnoredFile,
                // A change of git's configuration, and any refusal added later: Needs you all
                // the same.
                _ => Guard::GitConfig,
            };
            (guard, refusal)
        })
        .collect())
}
