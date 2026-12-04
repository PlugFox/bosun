//! `status.overview` (#4, #70): per repository of an identity, its state, the item in flight,
//! the last verdict and the control state, read from the identity's own store; and the
//! identity's accounts with their limit windows ahead and the limit hold (#10), only its own
//! (#2).

use std::process::Stdio;
use std::time::Duration;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    AccountLimit, BatchCheckParams, BatchCheckState, BatchCheckStatus, BatchCheckView,
    CurrentBatchCheckState, CurrentBatchCheckStatus, CurrentItem, LastVerdict, LimitWindowView,
    Method, Overview, RepoOverview, ReportedReserve, ReserveView, SessionSlots, StreamStatus, Wide,
    method,
};
use bosun_config::{Config, Queue, Repo};
use bosun_git::Git;
use bosun_store::{BatchCheckCommit, Reader, StoredItem};
use serde_json::Value;

use crate::api::{call, failed};
use crate::repo_set::Snapshot;
use crate::slots::SlotState;
use crate::state::{Served, State};

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The name of a repository's queue kind.
pub(crate) fn queue_kind(queue: Option<&Queue>) -> &'static str {
    match queue {
        Some(Queue::LocalFile { .. }) => "local_file",
        Some(Queue::Projects { .. }) => "projects_v2",
        Some(Queue::Board) => "board",
        Some(_) => "other",
        None => "none",
    }
}

/// Where a repository's queue is: the local file's path as configured, or `<owner>/<number>`
/// of a Projects v2 board.
pub(crate) fn queue_source(queue: Option<&Queue>) -> Option<String> {
    match queue {
        Some(Queue::LocalFile { file }) => Some(file.display().to_string()),
        Some(Queue::Projects { owner, number }) => Some(format!("{owner}/{number}")),
        Some(Queue::Board | _) | None => None,
    }
}

/// The `status.*` methods.
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    match name {
        method::StatusOverview::NAME => {
            call::<method::StatusOverview, _, _>(p, |p| async move {
                let served = state.identity(&p.identity)?;
                overview(state, served, &served.repos.snapshot()).await
            })
            .await
        }
        method::StatusBatchCheck::NAME => {
            call::<method::StatusBatchCheck, _, _>(p, |p| async move {
                batch_check(state.identity(&p.identity)?, &p).await
            })
            .await
        }
        method::StatusBatchCheckCurrent::NAME => {
            call::<method::StatusBatchCheckCurrent, _, _>(p, |p| async move {
                let served = state.identity(&p.identity)?;
                current_batch_check(
                    served.store.reader(),
                    &served.config_snapshot(),
                    &served.repos.snapshot(),
                    &p.repo,
                )
                .await
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

async fn batch_check(
    served: &Served,
    p: &BatchCheckParams,
) -> Result<BatchCheckStatus, ErrorObject> {
    let snapshot = served.repos.snapshot();
    if !snapshot.list.iter().any(|(name, _)| *name == p.repo) {
        return Err(ErrorObject::new(
            code::NOT_FOUND,
            "no such repository for this identity",
        ));
    }
    let commit = BatchCheckCommit::parse(&p.commit)
        .ok_or_else(|| ErrorObject::new(code::INVALID_PARAMS, "expected a full Git commit ID"))?;
    let history = served
        .store
        .reader()
        .batch_checks(batch_history_repo(&snapshot, &p.repo), &commit)
        .await
        .map_err(failed)?;
    // Mutant (`mutant_follow_batch_stable_wrong_commit`): present the last successful commit's
    // check as the requested commit's check, even if the commit IDs differ.
    let exact = if bosun_mutant::mutant!("mutant_follow_batch_stable_wrong_commit")
        && let Some(previous) = &history.last_successful_commit
        && let Some(previous) = BatchCheckCommit::parse(previous)
    {
        served
            .store
            .reader()
            .batch_checks(&p.repo, &previous)
            .await
            .map_err(failed)?
            .check
    } else {
        history.check
    };
    Ok(BatchCheckStatus {
        commit: commit.as_str().to_owned(),
        check: exact.map(batch_check_view),
        last_attempt: history.last_attempt.map(batch_check_view),
        last_successful_commit: history.last_successful_commit,
    })
}

/// The local tip projection used by native status, dashboard Progress and Telegram.
pub(crate) async fn current_batch_check(
    reader: &Reader,
    active: &Config,
    repos: &Snapshot,
    repo: &str,
) -> Result<CurrentBatchCheckStatus, ErrorObject> {
    batch_check_at_tip(
        reader,
        active,
        repos,
        repo,
        #[cfg(feature = "web")]
        None,
    )
    .await
}

#[cfg(feature = "web")]
pub(crate) async fn observed_batch_check(
    served: &Served,
    repos: &Snapshot,
    repo: &str,
) -> Result<CurrentBatchCheckStatus, ErrorObject> {
    batch_check_at_tip(
        served.store.reader(),
        &served.config_snapshot(),
        repos,
        repo,
        Some(&served.commits),
    )
    .await
}

async fn batch_check_at_tip(
    reader: &Reader,
    active: &Config,
    repos: &Snapshot,
    repo: &str,
    #[cfg(feature = "web")] observed: Option<&crate::commits::Commits>,
) -> Result<CurrentBatchCheckStatus, ErrorObject> {
    let selected = repos
        .list
        .iter()
        .find(|(name, _)| name == repo)
        .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, "no such repository for this identity"))?;
    // Mutant (`mutant_next_batch_current_defaults_to_first_repo`): observe the first
    // repository instead of the explicitly selected one.
    let (repo, config) =
        if bosun_mutant::mutant!("mutant_next_batch_current_defaults_to_first_repo") {
            repos.list.first().unwrap_or(selected)
        } else {
            selected
        };
    // Recipe changes can take effect while the execution binding remains in the repo set.
    let config = active
        .repos
        .get(repo)
        .filter(|active| active.identity == config.identity && active.key == config.key)
        .unwrap_or(config);
    #[cfg(feature = "web")]
    let tip = match observed {
        Some(commits) => commits.observed_tip(repo, config),
        None => local_tip(config).await,
    };
    #[cfg(not(feature = "web"))]
    let tip = local_tip(config).await;
    let history_error = |_| ErrorObject::new(code::FAILED, "could not read batch check history");
    let repo = batch_history_repo(repos, repo);
    let (history, skipped) = reader
        .batch_check_history_with_skip(repo, tip.as_ref())
        .await
        .map_err(history_error)?;
    // Mutant (`mutant_next_batch_current_uses_old_pass`): fill an unchecked tip's result with
    // the last historical pass.
    let check = if bosun_mutant::mutant!("mutant_next_batch_current_uses_old_pass")
        && history.check.is_none()
        && let Some(previous) = &history.last_successful_commit
        && let Some(previous) = BatchCheckCommit::parse(previous)
    {
        reader
            .batch_checks(repo, &previous)
            .await
            .map_err(history_error)?
            .check
    } else {
        history.check
    };
    let state = if config.post_batch.is_none() {
        CurrentBatchCheckState::Disabled
    } else if tip.is_none() {
        CurrentBatchCheckState::UnknownTip
    } else if check.is_some() {
        CurrentBatchCheckState::Checked
    } else if skipped {
        CurrentBatchCheckState::Skipped
    } else {
        CurrentBatchCheckState::Unchecked
    };
    Ok(CurrentBatchCheckStatus {
        state,
        current_commit: tip.map(|tip| tip.as_str().to_owned()),
        check: check.map(batch_check_view),
        last_attempt: history.last_attempt.map(batch_check_view),
        last_successful_commit: history.last_successful_commit,
    })
}

pub(crate) async fn local_tip(repo: &Repo) -> Option<BatchCheckCommit> {
    let reference = repo.landing.target.as_ref().map_or_else(
        || "HEAD".to_owned(),
        |branch| format!("refs/heads/{branch}"),
    );
    let git = Git::new(&repo.path);
    tokio::time::timeout(Duration::from_secs(2), async {
        // Exact ref lookup avoids Git's revision name fallback when the local branch is absent.
        let sha =
            local_git_output(&git, &["show-ref", "--verify", "--hash", "--", &reference]).await?;
        let tip = BatchCheckCommit::parse(sha.trim())?;
        let kind = local_git_output(&git, &["cat-file", "-t", tip.as_str()]).await?;
        (kind.trim() == "commit").then_some(tip)
    })
    .await
    .ok()?
}

async fn local_git_output(git: &Git, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::from(git.command_with_args(args));
    // A partial checkout must not turn an observation into a fetch or resolve replaced objects.
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = command.output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn batch_history_repo<'a>(repos: &'a Snapshot, repo: &'a str) -> &'a str {
    // Mutant (`mutant_next_pilot_batch_reads_wrong_repository`): read the first repository's
    // batch history when the operator explicitly selects a sibling in the same identity.
    if bosun_mutant::mutant!("mutant_next_pilot_batch_reads_wrong_repository") {
        repos.list.first().map_or(repo, |(name, _)| name.as_str())
    } else {
        repo
    }
}

fn batch_check_view(row: bosun_store::BatchCheckRow) -> BatchCheckView {
    use bosun_store::BatchCheckState as Stored;
    BatchCheckView {
        commit: row.commit,
        state: match row.state {
            Stored::Queued => BatchCheckState::Queued,
            Stored::InProgress => BatchCheckState::InProgress,
            Stored::Passed => BatchCheckState::Passed,
            Stored::Failed => BatchCheckState::Failed,
            Stored::Interrupted => BatchCheckState::Interrupted,
        },
        queued_ms: row.queued_ms,
        started_ms: row.started_ms,
        ended_ms: row.ended_ms,
        diagnostic: row.diagnostic,
    }
}

pub(crate) async fn overview(
    state: &State,
    served: &Served,
    snapshot: &Snapshot,
) -> Result<Overview, ErrorObject> {
    let now = now_ms();
    // One snapshot for the whole overview, so the names and the rows agree.
    let names: Vec<String> = snapshot.list.iter().map(|(name, _)| name.clone()).collect();
    let control = state.control.status(&served.name, &names, now);
    let items = served.store.reader().items(false).await.map_err(failed)?;
    let accounts = accounts(state, served, now).await?;
    // The lease manager, read once for every repository of the identity.
    let waits = crate::leases::waits_of(state, served);
    let slots = state.control.slots_of(&served.name);
    let mut repos = Vec::new();
    for ((name, repo), held) in snapshot.list.iter().zip(&control.repos) {
        let mine: Vec<&StoredItem> = items
            .iter()
            .filter(|i| crate::executor::of_repo(i, name, repo))
            .collect();
        let current = mine.iter().find(|i| i.item.state.is_active()).copied();
        // The item in flight, else the one that moved last.
        let latest = current.or_else(|| mine.iter().max_by_key(|i| i.updated_ms).copied());
        let last_verdict = match latest {
            Some(item) => last_verdict(served, item).await?,
            None => None,
        };
        repos.push(RepoOverview {
            repo: name.clone(),
            path: repo.path.display().to_string(),
            queue: queue_kind(repo.queue.as_ref()).to_owned(),
            queue_source: queue_source(repo.queue.as_ref()),
            state: if current.is_some() { "working" } else { "idle" }.to_owned(),
            hold: held.hold.clone(),
            tripped: held.tripped.clone(),
            current: current.map(|i| CurrentItem {
                item: i.item.id.to_string(),
                state: i.item.state.as_str().to_owned(),
                detail: crate::events::reason_of(i.item.state),
                attempt: i.item.attempt.as_ref().map_or(0, |a| a.number),
                since_ms: i.updated_ms,
                waiting: crate::leases::waiting_in(&waits, &i.item.id),
            }),
            last_verdict,
            waiting: crate::blockers::waiting_in(state, name, &items),
            priority: repo.priority,
            slot: slots
                .as_ref()
                .and_then(|view| match view.repos.get(name)? {
                    SlotState::Held => Some("held"),
                    SlotState::Wanting => Some("waiting"),
                    SlotState::Idle | SlotState::Starting => None,
                })
                .map(str::to_owned),
        });
    }
    Ok(Overview {
        identity: served.name.clone(),
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        started_ms: state.started_ms,
        now_ms: now,
        killed: control.killed,
        paused: control.paused,
        daily_cap_until_ms: control.daily_cap_until_ms,
        accounts,
        sessions: slots.map(|view| SessionSlots {
            limit: view.limit,
            held: view.held,
        }),
        events: StreamStatus {
            epoch: served.events.epoch().to_owned(),
            head: served.events.head(),
            subscribers: served.events.subscribers() as u64,
        },
        repos,
    })
}

/// The accounts of `served`'s identity: its windows ahead of `now` from its own store, grouped
/// by provider in the store's order, each with the identity's own hold of that provider and its
/// reserve; and a held provider or one with a reserve, with no window. Nothing of another
/// identity is read (#2).
async fn accounts(
    state: &State,
    served: &Served,
    now: i64,
) -> Result<Vec<AccountLimit>, ErrorObject> {
    let rows = served
        .store
        .reader()
        .limit_windows(now)
        .await
        .map_err(failed)?;
    let mut accounts: Vec<AccountLimit> = Vec::new();
    for row in rows {
        let view = LimitWindowView {
            kind: row.kind,
            start_ms: row.start_ms,
            reset_ms: row.reset_ms,
            source: row.source.as_str().to_owned(),
        };
        // The store reads the rows by provider: a provider's rows are consecutive.
        if accounts.last().is_none_or(|a| a.provider != row.provider) {
            let held_until_ms = state.control.limit_until(&served.name, &row.provider, now);
            accounts.push(AccountLimit {
                provider: row.provider,
                held_until_ms,
                windows: Vec::new(),
                reserve: None,
            });
        }
        let Some(account) = accounts.last_mut() else {
            continue;
        };
        if bosun_mutant::mutant!("mutant_overview_window_unread") {
            // Mutant (`mutant_overview_window_unread`): every account's windows are left empty.
            continue;
        }
        account.windows.push(view);
    }
    for (provider, until) in state.control.limits_of(&served.name, now) {
        if !accounts.iter().any(|a| a.provider == provider) {
            accounts.push(AccountLimit {
                provider,
                held_until_ms: Some(until),
                windows: Vec::new(),
                reserve: None,
            });
        }
    }
    for provider in state.control.reserves_of(&served.name) {
        if !accounts.iter().any(|a| a.provider == provider) {
            accounts.push(AccountLimit {
                provider,
                held_until_ms: None,
                windows: Vec::new(),
                reserve: None,
            });
        }
    }
    // Only the identity's own figure (#2).
    for account in &mut accounts {
        account.reserve = state
            .control
            .reserve_of(&served.name, &account.provider)
            .map(|r| ReserveView {
                share_pct: r.share_pct,
                kind: r.kind,
                size_eqv: r.size_eqv.map(Wide),
                used_eqv: Wide(r.used_eqv),
                limit_eqv: Wide(r.limit_eqv),
                reported: r.reported.map(|r| ReportedReserve {
                    window_minutes: r.window_minutes,
                    used_pct: f64::from(r.used_bp) / 100.0,
                    limit_pct: r.limit_bp / 100,
                    reset_ms: r.reset_ms,
                    observed_ms: r.observed_ms,
                }),
                held: r.held,
            });
    }
    accounts.sort_by(|a, b| a.provider.cmp(&b.provider));
    Ok(accounts)
}

/// The last verdict run of `item` that finished.
async fn last_verdict(
    served: &Served,
    item: &StoredItem,
) -> Result<Option<LastVerdict>, ErrorObject> {
    let runs = served
        .store
        .reader()
        .verdict_runs(&item.item.id)
        .await
        .map_err(failed)?;
    Ok(runs.into_iter().rev().find_map(|run| {
        Some(LastVerdict {
            item: item.item.id.to_string(),
            attempt: run.attempt,
            run: run.run,
            result: crate::events::run_result_name(run.result?).to_owned(),
            ended_ms: run.ended_ms?,
        })
    }))
}
