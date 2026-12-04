//! Scoped local status for one exact card.

use bosun_api::rpc::ErrorObject;
use bosun_api::{
    CARD_SUMMARY_DEPENDENCY_LIMIT, CardReadyWait, CardSummary, CardSummaryDependency,
    CardSummaryParams, CardVerdictSummary, ReadyWaitReason,
};
use bosun_core::ItemId;
use bosun_store::{CardColumn, CardSummarySource};

use super::{direct_dependencies, not_found, repo_of};
use crate::api::failed;
use crate::blockers::{observed_ready, ready_control_wait};
use crate::board::item_id;
use crate::executor::{now_ms, queue_column};
use crate::state::{Served, State};

pub(super) async fn read(state: &State, p: CardSummaryParams) -> Result<CardSummary, ErrorObject> {
    let served = state.identity(&p.identity)?;
    let reader = served.store.reader();
    let row = reader
        .card_summary_source(p.card, p.repo.as_deref())
        .await
        .map_err(failed)?
        .ok_or_else(|| not_found(p.card))?;
    let mut refs = direct_dependencies(&row.body);
    let ids: Vec<_> = refs.by_ref().take(CARD_SUMMARY_DEPENDENCY_LIMIT).collect();
    let dependencies_truncated = refs.next().is_some();
    let resolved = reader
        .card_dependency_states(&row.repo, &ids)
        .await
        .map_err(failed)?;
    let dependencies = ids
        .into_iter()
        .map(|card| {
            let status = resolved.get(&card);
            CardSummaryDependency {
                card,
                column: status.map(|&(column, _)| queue_column(column).name().to_owned()),
                archived: status.map(|&(_, archived)| archived),
            }
        })
        .collect();
    let repo = repo_of(&row.repo);
    let (last_verdict, ready_wait) =
        if row.column == CardColumn::Ready && !row.closed && !row.archived {
            match card_wait(state, served, p.card, &row).await {
                Ok(wait) => (None, Some(wait)),
                Err(reason) => {
                    let wait = CardReadyWait {
                        reason,
                        valid_for_ms: None,
                    };
                    (completed_verdict(reader, repo, p.card).await?, Some(wait))
                }
            }
        } else {
            (completed_verdict(reader, repo, p.card).await?, None)
        };
    Ok(CardSummary {
        card: p.card,
        repo: repo.map(str::to_owned),
        title: row.title,
        column: queue_column(row.column).name().to_owned(),
        last_verdict,
        ready_wait,
        dependencies,
        dependencies_truncated,
    })
}

async fn completed_verdict(
    reader: &bosun_store::Reader,
    repo: Option<&str>,
    card: u64,
) -> Result<Option<CardVerdictSummary>, ErrorObject> {
    let Some(repo) = repo else {
        return Ok(None);
    };
    Ok(reader
        .latest_completed_verdict_result(&ItemId::new(item_id(repo, card)))
        .await
        .map_err(failed)?
        .map(|(attempt, result)| CardVerdictSummary {
            attempt,
            result: crate::events::run_result_name(result).to_owned(),
        }))
}

pub(super) async fn card_wait(
    state: &State,
    served: &Served,
    card: u64,
    row: &CardSummarySource,
) -> Result<CardReadyWait, ReadyWaitReason> {
    use ReadyWaitReason::{Dependencies, Stale, Unavailable};

    let name = &row.repo;
    let config = served.config_snapshot();
    let repo = config.repos.get(name).ok_or(Unavailable)?;
    if repo.identity != served.name || !matches!(repo.queue, Some(bosun_config::Queue::Board)) {
        return Err(Unavailable);
    }
    let board_revision = served
        .store
        .reader()
        .ready_board_revision(name)
        .await
        .map_err(|_| Unavailable)?;
    if board_revision != row.board_revision || config != served.config_snapshot() {
        return Err(Stale);
    }
    let control_revision = state.control.revision();
    let control = state
        .control
        .status(&served.name, std::slice::from_ref(name), now_ms());
    if let Some(reason) = ready_control_wait(&control) {
        return Ok(CardReadyWait {
            reason,
            valid_for_ms: None,
        });
    }
    let (poll, remaining) =
        observed_ready(state, served, name, Some(board_revision), control_revision)?;
    let reason = if poll.candidate == Some(card) {
        poll.candidate_wait(state, served, name, card)
            .ok_or(Stale)?
    } else if poll.dependencies.contains(&card) {
        Dependencies
    } else {
        return Err(Unavailable);
    };
    Ok(CardReadyWait {
        reason,
        valid_for_ms: Some(remaining),
    })
}
