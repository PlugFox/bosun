//! Copies a legacy board into the identity's store, keeping the original card numbers.
//!
//! Item rows keep their `<repo>#<card>` keys and history. A migrated item's `item.card_key`
//! still holds the legacy board's number as text, when set. The own board looks up items by
//! item key and never reads `item.card_key`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CardMigrateParams, CardMigration};
use bosun_config::Queue;
use bosun_queue::claim::CLAIM_KEY_PREFIX;
use bosun_queue::{Card, Changes, LocalFile};
use bosun_store::{CardActor, CardOrigin, NewCard, Reader, Write};

use super::in_flight;
use crate::api::failed;
use crate::board::{blocking, board_of, repo_named};
use crate::executor::board::Shared;
use crate::executor::{now_ms, of_repo, store_column};
use crate::state::{Served, State};

pub(super) async fn run(
    state: &State,
    served: &Served,
    params: CardMigrateParams,
) -> Result<CardMigration, ErrorObject> {
    let (_, repo) = repo_named(state, served, &params.repo)?;
    let (source, local): (Shared, bool) = match &params.file {
        Some(file) if Path::new(file).is_absolute() => (Arc::new(LocalFile::new(file)), true),
        Some(_) => {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "pass an absolute path to --file",
            ));
        }
        None => match &repo.queue {
            Some(Queue::LocalFile { .. } | Queue::Projects { .. }) => (
                board_of(served, &params.repo).map_err(failed)?,
                matches!(repo.queue, Some(Queue::LocalFile { .. })),
            ),
            Some(Queue::Board) => {
                return Err(failed(
                    "already on bosun's board; pass --file to copy a local-file board into it",
                ));
            }
            _ => {
                return Err(failed(
                    "no legacy board is served; pass --file to copy a local board",
                ));
            }
        },
    };

    let control = &state.control;
    let _claim_lock = control.lock_claims(&params.repo).await;
    let require_pause = || {
        if params.file.is_none() && !control.manually_paused(&served.name, &params.repo) {
            return Err(failed(format!(
                "pause the repository first with bosun pause --repo {}",
                params.repo
            )));
        }
        Ok(())
    };
    require_pause()?;
    let reader = served.store.reader();
    // Mutant (`mutant_migrate_in_flight_allowed`): copy even with an item in flight.
    if !bosun_mutant::mutant!("mutant_migrate_in_flight_allowed")
        && reader
            .items(true)
            .await
            .map_err(failed)?
            .iter()
            .any(|item| of_repo(item, &params.repo, &repo))
    {
        return Err(failed(
            "an item is in flight; drain In progress and Verify first",
        ));
    }

    let changes = blocking(move || source.poll(None)).await.map_err(failed)?;
    if changes
        .cards
        .iter()
        .any(|card| in_flight(store_column(card.column)))
    {
        return Err(failed(
            "the source has cards in flight; drain In progress and Verify first",
        ));
    }
    let (report, batch) = prepare(reader, &params.repo, changes, local).await?;
    require_pause()?;
    // Mutant (`mutant_migrate_dry_run_writes`): apply the batch in a dry run.
    if !batch.is_empty()
        && (!params.dry_run || bosun_mutant::mutant!("mutant_migrate_dry_run_writes"))
    {
        served.store.writer().write(batch).await.map_err(failed)?;
    }
    Ok(report)
}

async fn prepare(
    reader: &Reader,
    repo: &str,
    changes: Changes,
    local: bool,
) -> Result<(CardMigration, Vec<Write>), ErrorObject> {
    let mut report = CardMigration {
        columns: BTreeMap::new(),
        skipped: 0,
        dropped_claim_markers: 0,
        highest_id: None,
        drafts_left_behind: changes.unnumbered_drafts,
    };
    let mut collisions = Vec::new();
    let mut batch = Vec::new();
    let at_ms = now_ms();
    for card in changes
        .cards
        .into_iter()
        .filter(|card| local || !card.draft)
    {
        let id = card.id.0;
        report.highest_id = report.highest_id.max(Some(id));
        let key = format!("migrate:{repo}:{id}");
        if let Some(existing) = reader.card(id).await.map_err(failed)? {
            if existing.key == key {
                report.skipped += 1;
            } else {
                // Mutant (`mutant_migrate_collision_skipped`): skip the occupied number.
                if !bosun_mutant::mutant!("mutant_migrate_collision_skipped") {
                    collisions.push(format!("C-{id}"));
                }
            }
            continue;
        }
        if id == i64::MAX.unsigned_abs() {
            return Err(failed(format!(
                "card C-{id} leaves no room for the next card id; use a smaller source number"
            )));
        }
        if card.title.is_empty() {
            return Err(failed(format!(
                "set a title on source card {repo}#{id} first"
            )));
        }
        *report
            .columns
            .entry(card.column.name().to_owned())
            .or_default() += 1;
        report.dropped_claim_markers += copy(&mut batch, repo, key, card, at_ms);
    }
    if !collisions.is_empty() {
        return Err(failed(format!(
            "card numbers already in use: {}; use a destination where these numbers are free",
            collisions.join(", ")
        )));
    }
    Ok((report, batch))
}

/// The store appends each creation below earlier cards in the batch and on the board.
fn copy(batch: &mut Vec<Write>, repo: &str, key: String, card: Card, at_ms: i64) -> usize {
    let id = card.id.0;
    batch.push(Write::CardCreated(NewCard {
        key,
        id: Some(id),
        repo: repo.to_owned(),
        title: card.title,
        body: card.body,
        column: store_column(card.column),
        labels: card.labels,
        origin: CardOrigin::Import,
        origin_key: None,
        actor: CardActor::Import,
        at_ms,
    }));
    if card.closed {
        batch.push(Write::CardClosed {
            card: id,
            closed: true,
            actor: CardActor::Import,
            at_ms,
        });
    }
    let mut dropped = 0;
    for comment in card.comments {
        // Mutant (`mutant_migrate_claim_marker_kept`): carry old claims onto the new board.
        if !bosun_mutant::mutant!("mutant_migrate_claim_marker_kept")
            && comment
                .key
                .as_deref()
                .is_some_and(|key| key.starts_with(CLAIM_KEY_PREFIX))
        {
            dropped += 1;
            continue;
        }
        batch.push(Write::CardCommented {
            card: id,
            author: comment.author,
            key: comment.key,
            body: comment.body,
            upsert: false,
            actor: CardActor::Import,
            at_ms,
        });
    }
    dropped
}
