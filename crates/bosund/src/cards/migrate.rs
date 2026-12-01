//! Copies a legacy board into the identity's store, keeping or renumbering its cards.
//!
//! The first transaction copies the cards in board order, with their comments and any new Done
//! items. Renumbering then reads the allocated ids back by the creation keys and updates the
//! bodies in a second transaction. After a crash between these transactions, rerun with
//! `--renumber` and the same source board. It finds the cards by key and finishes their bodies.
//! Old item rows and transcripts retain their `<repo>#<number>` keys.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CardMigrateParams, CardMigration};
use bosun_config::Queue;
use bosun_queue::claim::CLAIM_KEY_PREFIX;
use bosun_queue::contract::{Contract, ContractError, rewrite_blocked_by};
use bosun_queue::{Card, Column, LocalFile};
use bosun_store::{
    CardActor, CardEventRow, CardOrigin, ImportedCard, ImportedComment, NewCard, Reader, Write,
};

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
    let cards: Vec<_> = changes
        .cards
        .into_iter()
        .filter(|card| local || !card.draft)
        .collect();
    let (mut report, copies) = prepare(reader, &params, &cards, changes.unnumbered_drafts).await?;
    if params.renumber {
        report_blockers(&cards, &mut report);
    }
    require_pause()?;
    let writer = served.store.writer();
    // Mutant (`mutant_migrate_dry_run_writes`): apply the batch in a dry run.
    if !copies.is_empty()
        && (!params.dry_run || bosun_mutant::mutant!("mutant_migrate_dry_run_writes"))
    {
        writer
            .write(vec![Write::CardsImported {
                repo_key: repo.key,
                cards: copies,
            }])
            .await
            .map_err(failed)?;
    }
    if params.renumber && !params.dry_run {
        let edits = finish_bodies(reader, &params.repo, &cards, &mut report).await?;
        if !edits.is_empty() {
            writer.write(edits).await.map_err(failed)?;
        }
    }
    Ok(report)
}

fn creation_key(repo: &str, old: u64) -> String {
    format!("migrate:{repo}:{old}")
}

async fn prepare(
    reader: &Reader,
    params: &CardMigrateParams,
    cards: &[Card],
    drafts_left_behind: Option<usize>,
) -> Result<(CardMigration, Vec<ImportedCard>), ErrorObject> {
    let mut report = CardMigration {
        columns: BTreeMap::new(),
        skipped: 0,
        dropped_claim_markers: 0,
        highest_id: None,
        drafts_left_behind,
        renumbered: BTreeMap::new(),
        dangling_blocked_by: BTreeMap::new(),
        unparsed_contracts: Vec::new(),
    };
    let repo = &params.repo;
    let mut collisions = Vec::new();
    let mut copies = Vec::new();
    let at_ms = now_ms();
    for card in cards {
        let id = card.id.0;
        report.highest_id = report.highest_id.max(Some(id));
        let key = creation_key(repo, id);
        if reader.card_by_key(&key).await.map_err(failed)?.is_some() {
            report.skipped += 1;
            continue;
        }
        if !params.renumber && reader.card(id).await.map_err(failed)?.is_some() {
            // Mutant (`mutant_migrate_collision_skipped`): skip the occupied number.
            if !bosun_mutant::mutant!("mutant_migrate_collision_skipped") {
                collisions.push(format!("C-{id}"));
            }
            continue;
        }
        if !params.renumber && id == i64::MAX.unsigned_abs() {
            return Err(failed(format!(
                "card C-{id} leaves no room for the next card id; use a smaller source number"
            )));
        }
        if card.title.is_empty() {
            return Err(failed(format!(
                "set a title on source card {repo}#{id} first"
            )));
        }
        let column = if params.renumber && card.column == Column::NeedsYou {
            Column::Backlog
        } else {
            card.column
        };
        *report.columns.entry(column.name().to_owned()).or_default() += 1;
        copies.push(copy(
            &mut report,
            repo,
            key,
            card,
            column,
            params.renumber,
            at_ms,
        ));
    }
    if !collisions.is_empty() {
        return Err(failed(format!(
            "card numbers already in use: {}; use a destination where these numbers are free",
            collisions.join(", ")
        )));
    }
    Ok((report, copies))
}

fn copy(
    report: &mut CardMigration,
    repo: &str,
    key: String,
    card: &Card,
    column: Column,
    renumber: bool,
    at_ms: i64,
) -> ImportedCard {
    let id = card.id.0;
    let mut comments = Vec::new();
    for comment in &card.comments {
        // Mutant (`mutant_migrate_claim_marker_kept`): carry old claims onto the new board.
        if !bosun_mutant::mutant!("mutant_migrate_claim_marker_kept")
            && comment
                .key
                .as_deref()
                .is_some_and(|key| key.starts_with(CLAIM_KEY_PREFIX))
        {
            report.dropped_claim_markers += 1;
            continue;
        }
        comments.push(ImportedComment {
            author: comment.author.clone(),
            key: comment.key.clone(),
            body: comment.body.clone(),
        });
    }
    if column != card.column {
        comments.push(ImportedComment {
            author: "import".to_owned(),
            key: None,
            body: format!("Card {repo}#{id} was in Needs you on the old board."),
        });
    }
    ImportedCard {
        card: NewCard {
            key,
            id: (!renumber).then_some(id),
            repo: repo.to_owned(),
            title: card.title.clone(),
            body: card.body.clone(),
            column: store_column(column),
            labels: card.labels.clone(),
            origin: CardOrigin::Import,
            origin_key: None,
            actor: CardActor::Import,
            at_ms,
        },
        // Mutant (`mutant_migrate_origin_unrecorded`): omit the old number from the creation event.
        migrated_from: (renumber && !bosun_mutant::mutant!("mutant_migrate_origin_unrecorded"))
            .then_some(id),
        closed: card.closed,
        comments,
        // Mutant (`mutant_migrate_done_without_item`): skip the new item for a renumbered Done card.
        done: column == Column::Done
            && !(renumber && bosun_mutant::mutant!("mutant_migrate_done_without_item")),
    }
}

fn report_blockers(cards: &[Card], report: &mut CardMigration) {
    let numbers: BTreeSet<_> = cards.iter().map(|card| card.id).collect();
    for card in cards {
        match Contract::parse(&card.body) {
            Ok(contract) => {
                let dangling: Vec<_> = contract
                    .blocked_by
                    .into_iter()
                    .filter(|id| !numbers.contains(id))
                    .map(|id| id.0)
                    .collect();
                if !dangling.is_empty() {
                    report.dangling_blocked_by.insert(card.id.0, dangling);
                }
            }
            Err(errors) if errors.as_slice() == [ContractError::NoBlock] => {}
            Err(_) => report.unparsed_contracts.push(card.id.0),
        }
    }
}

async fn finish_bodies(
    reader: &Reader,
    repo: &str,
    cards: &[Card],
    report: &mut CardMigration,
) -> Result<Vec<Write>, ErrorObject> {
    let mut rows = Vec::new();
    for card in cards {
        let old = card.id.0;
        let row = reader
            .card_by_key(&creation_key(repo, old))
            .await
            .map_err(failed)?
            .ok_or_else(|| failed(format!("could not read back migrated card {repo}#{old}")))?;
        report.renumbered.insert(old, row.id);
        rows.push(row);
    }
    // Mutant (`mutant_migrate_blocked_by_stale`): leave the original blockers in the copies.
    if bosun_mutant::mutant!("mutant_migrate_blocked_by_stale") {
        return Ok(Vec::new());
    }
    let mut edits = Vec::new();
    for row in rows {
        if row.repo != repo {
            continue;
        }
        let Some(body) = rewrite_blocked_by(&row.body, &report.renumbered) else {
            continue;
        };
        let events = reader.card_events(row.id).await.map_err(failed)?;
        // Finish only an original renumbered body. An allocated id can also be a source
        // number, so rewriting an already edited body could follow the map a second time.
        if events.iter().any(|event| event.migrated_from().is_some())
            && !events.iter().any(CardEventRow::edited_body)
        {
            let card = row.id;
            edits.extend([
                Write::CardUnchanged(Box::new(row)),
                Write::CardEdited {
                    card,
                    title: None,
                    body: Some(body),
                    labels: None,
                    repo: None,
                    actor: CardActor::Import,
                    at_ms: now_ms(),
                },
            ]);
        }
    }
    Ok(edits)
}
