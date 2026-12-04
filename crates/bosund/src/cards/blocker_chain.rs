//! Bounded traversal of a selected card's contract dependencies, in contract order.

use std::collections::BTreeMap;

use bosun_api::rpc::ErrorObject;
use bosun_api::{
    CARD_BLOCKER_CHAIN_DEPTH, CARD_BLOCKER_CHAIN_ROWS, CardBlockerChain, CardBlockerNode,
    CardBlockerRevisit, CardBlockerStatus, CardBlockerTarget, CardSummaryParams,
};
use bosun_store::{CardColumn, CardSummarySource};

use super::{direct_dependencies, not_found, repo_of, summary::card_wait};
use crate::api::failed;
use crate::executor::queue_column;
use crate::state::{Served, State};

pub(super) async fn read(
    state: &State,
    params: CardSummaryParams,
) -> Result<CardBlockerChain, ErrorObject> {
    let served = state.identity(&params.identity)?;
    let root = served
        .store
        .reader()
        .card_summary_source(params.card, params.repo.as_deref())
        .await
        .map_err(failed)?
        .ok_or_else(|| not_found(params.card))?;
    let mut chain = Chain {
        state,
        served,
        repo: &root.repo,
        path: vec![params.card],
        seen: BTreeMap::new(),
        remaining: CARD_BLOCKER_CHAIN_ROWS,
        truncated: false,
    };
    let target = chain.target(params.card, &root).await;
    chain
        .seen
        .insert(params.card, (status(&root), Some(target)));
    let blockers = chain.follow(&root.body, 1).await?;
    Ok(CardBlockerChain {
        identity: params.identity,
        card: params.card,
        repo: repo_of(&root.repo).map(str::to_owned),
        blockers,
        truncated: chain.truncated,
    })
}

struct Chain<'a> {
    state: &'a State,
    served: &'a Served,
    repo: &'a str,
    path: Vec<u64>,
    seen: BTreeMap<u64, (CardBlockerStatus, Option<CardBlockerTarget>)>,
    remaining: usize,
    truncated: bool,
}

impl Chain<'_> {
    async fn follow(&mut self, body: &str, depth: u8) -> Result<Vec<CardBlockerNode>, ErrorObject> {
        let mut blockers = Vec::new();
        for card in direct_dependencies(body) {
            if depth > CARD_BLOCKER_CHAIN_DEPTH || self.remaining == 0 {
                self.truncated = true;
                break;
            }
            self.remaining -= 1;
            if let Some((status, target)) = self.seen.get(&card) {
                let revisit = if self.path.contains(&card) {
                    // Mutant (`mutant_more_blocker_chain_visits_cycle_forever`): follow the
                    // ancestor again. The independent depth and row limits still bound the read.
                    (!bosun_mutant::mutant!("mutant_more_blocker_chain_visits_cycle_forever"))
                        .then_some(CardBlockerRevisit::Cycle)
                } else {
                    Some(CardBlockerRevisit::Repeated)
                };
                if let Some(revisit) = revisit {
                    blockers.push(CardBlockerNode {
                        card,
                        status: *status,
                        target: target.clone(),
                        revisit: Some(revisit),
                        blockers: Vec::new(),
                    });
                    continue;
                }
            }

            let (status, target, body) = self.resolve(card).await?;
            self.seen.insert(card, (status, target.clone()));
            let children = if let Some(body) = body {
                self.path.push(card);
                let children = Box::pin(self.follow(&body, depth + 1)).await?;
                self.path.pop();
                children
            } else {
                Vec::new()
            };
            blockers.push(CardBlockerNode {
                card,
                status,
                target,
                revisit: None,
                blockers: children,
            });
        }
        Ok(blockers)
    }

    async fn resolve(
        &self,
        card: u64,
    ) -> Result<(CardBlockerStatus, Option<CardBlockerTarget>, Option<String>), ErrorObject> {
        let Some(row) = self
            .served
            .store
            .reader()
            .card_summary_source(card, None)
            .await
            .map_err(failed)?
        else {
            return Ok((CardBlockerStatus::Missing, None, None));
        };
        if row.repo != self.repo {
            return Ok((CardBlockerStatus::CrossRepository, None, None));
        }
        let target = self.target(card, &row).await;
        Ok((
            status(&row),
            Some(target),
            (!row.archived).then_some(row.body),
        ))
    }

    async fn target(&self, card: u64, row: &CardSummarySource) -> CardBlockerTarget {
        let wait = if row.column == CardColumn::Ready && !row.closed && !row.archived {
            card_wait(self.state, self.served, card, row)
                .await
                .ok()
                .map(|wait| wait.reason)
        } else {
            None
        };
        CardBlockerTarget {
            title: row.title.clone(),
            column: queue_column(row.column).name().to_owned(),
            wait,
        }
    }
}

fn status(row: &CardSummarySource) -> CardBlockerStatus {
    if row.archived {
        CardBlockerStatus::Archived
    } else {
        CardBlockerStatus::Local
    }
}
