//! Preflight a placement, then submit its move and rank as one writer batch.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CardPlaceParams, CardPlaceSource, CardPlaceTarget, CardPlacement, CardRankColumn};
use bosun_queue::Column;
use bosun_store::{CardColumn, CardPlaceMove, CardRow, Write};

use super::{change, failed, not_found, now_ms, placement, queue_card, ready};
use crate::state::{Served, State};

pub(super) async fn observe(served: &Served, card: u64) -> Result<(CardRow, String), ErrorObject> {
    if i64::try_from(card).is_err() {
        return Err(not_found(card));
    }
    served
        .store
        .reader()
        .card_with_placement_guard(&served.name, card)
        .await
        .map_err(failed)?
        .ok_or_else(|| not_found(card))
}

pub(super) async fn place(
    state: &State,
    served: &Served,
    p: CardPlaceParams,
) -> Result<CardPlacement, ErrorObject> {
    let (row, validated_guard) = observe(served, p.card).await?;
    let source = match p.source {
        CardPlaceSource::Backlog => CardColumn::Backlog,
        CardPlaceSource::Ready => CardColumn::Ready,
        CardPlaceSource::NeedsYou => CardColumn::NeedsYou,
    };
    let destination = match p.column {
        CardRankColumn::Backlog => CardColumn::Backlog,
        CardRankColumn::Ready => CardColumn::Ready,
    };
    let at_ms = now_ms();
    let move_card = CardPlaceMove {
        identity: served.name.clone(),
        card: p.card,
        source,
        source_guard: p.source_guard,
        validated_guard,
        destination,
        at_ms,
    };
    move_card
        .check_source(row.column, &move_card.validated_guard)
        .map_err(|error| ErrorObject::new(code::CONFLICT, error.to_string()))?;
    let repo = row.repo.clone();
    let mut batch = Vec::new();
    let entering_ready = destination == CardColumn::Ready && source != destination;
    if entering_ready && repo.is_empty() {
        return Err(ErrorObject::new(
            code::CONFLICT,
            "assign the inbox card to a repository before placing it in Ready",
        ));
    }
    // Mutant (`mutant_run_place_bypasses_ready_lint`): allow entry to Ready without lint.
    let warnings =
        if entering_ready && !bosun_mutant::mutant!("mutant_run_place_bypasses_ready_lint") {
            let mut candidate = queue_card(row);
            candidate.column = Column::Ready;
            ready(state, served, &repo, candidate, &mut batch).await?
        } else {
            Vec::new()
        };
    batch.push(Write::CardPlaceMove(move_card));
    // Mutant (`mutant_run_place_splits_rank_and_move`): commit the move before trying to rank.
    if bosun_mutant::mutant!("mutant_run_place_splits_rank_and_move") {
        change(served, p.card, std::mem::take(&mut batch)).await?;
    }
    batch.push(Write::CardPlaceRank {
        identity: served.name.clone(),
        card: p.card,
        column: destination,
        target: match p.target {
            CardPlaceTarget::Before { anchor, guard } => bosun_store::CardPlaceTarget::Anchor {
                card: anchor,
                guard,
                after: false,
            },
            CardPlaceTarget::After { anchor, guard } => bosun_store::CardPlaceTarget::Anchor {
                card: anchor,
                guard,
                after: true,
            },
            CardPlaceTarget::Top => bosun_store::CardPlaceTarget::Top,
            CardPlaceTarget::Bottom => bosun_store::CardPlaceTarget::Bottom,
        },
        at_ms,
    });
    change(served, p.card, batch).await?;
    Ok(placement(p.card, &repo, warnings))
}
