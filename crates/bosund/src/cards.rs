//! The `card.*` methods of the identity's own board (#300). Writes take the operator token
//! and record the user as the actor. The loop sees the writes and publishes `queue_changed`
//! when its next poll detects a board change.

mod blocker_chain;
mod export;
mod link;
mod migrate;
mod page;
pub(crate) mod place;
pub(crate) mod ready_preview;
mod summary;

use std::fmt::Write as _;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CardArchiveParams, CardChanged, CardDaemonComment, CardDetail, CardEditParams, CardEdited,
    CardHistoryEntry, CardJournalEntry, CardList, CardListParams, CardListRow, CardMoveParams,
    CardNewParams, CardPlacement, CardRankColumn, CardRankParams, CardRankPosition, CardRunSummary,
    CardVerdictSummary, LintFinding, Method, method,
};
use bosun_config::Repo;
use bosun_queue::{Card, Column, Contract, marker};
use bosun_store::{CardActor, CardColumn, CardOrigin, CardRow, NewCard, Write};
use serde_json::Value;

use crate::api::{call, failed, result};
use crate::board::{blocking, board_of, item_id, lint_card, repo_named};
use crate::executor::provider::static_findings;
use crate::executor::{now_ms, queue_card, queue_column, store_column};
use crate::state::{Served, State};

#[allow(clippy::too_many_lines, reason = "one arm per card method")]
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    match name {
        method::CardNew::NAME => call::<method::CardNew, _, _>(p, |p| create(state, p, None)).await,
        method::CardEdit::NAME => {
            call::<method::CardEdit, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                edit(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardMove::NAME => {
            call::<method::CardMove, _, _>(p, |p| async move {
                // Mutant (`mutant_api_card_no_operator`): moving a card skips authorization.
                if !bosun_mutant::mutant!("mutant_api_card_no_operator") {
                    state.control.authorize(&p.operator)?;
                }
                move_card(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardRank::NAME => {
            call::<method::CardRank, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                rank(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardPlace::NAME => {
            call::<method::CardPlace, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                place::place(state, state.identity(&p.identity)?, p, None).await
            })
            .await
        }
        method::CardReadyPreview::NAME => {
            call::<method::CardReadyPreview, _, _>(p, |p| ready_preview::read(state, p, None)).await
        }
        method::CardComment::NAME => {
            call::<method::CardComment, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                let served = state.identity(&p.identity)?;
                get(state, served, p.card).await?;
                change(
                    served,
                    p.card,
                    vec![Write::CardCommented {
                        card: p.card,
                        author: "user".into(),
                        key: None,
                        body: p.body,
                        upsert: false,
                        actor: CardActor::User,
                        at_ms: now_ms(),
                    }],
                )
                .await
            })
            .await
        }
        method::CardClose::NAME => {
            call::<method::CardClose, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                let served = state.identity(&p.identity)?;
                get(state, served, p.card).await?;
                change(
                    served,
                    p.card,
                    vec![Write::CardClosed {
                        card: p.card,
                        closed: p.closed,
                        actor: CardActor::User,
                        at_ms: now_ms(),
                    }],
                )
                .await
            })
            .await
        }
        method::CardArchive::NAME => {
            call::<method::CardArchive, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                archive(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardShow::NAME => {
            call::<method::CardShow, _, _>(p, |p| async move {
                let served = state.identity(&p.identity)?;
                let (row, guard) = place::observe(served, p.card).await?;
                show(served, row, guard).await
            })
            .await
        }
        method::CardSummary::NAME => {
            call::<method::CardSummary, _, _>(p, |p| summary::read(state, p)).await
        }
        method::CardBlockerChain::NAME => {
            call::<method::CardBlockerChain, _, _>(p, |p| blocker_chain::read(state, p)).await
        }
        method::CardList::NAME => {
            call::<method::CardList, _, _>(p, |p| async move {
                list(state.identity(&p.identity)?, &p).await
            })
            .await
        }
        method::CardPage::NAME => {
            call::<method::CardPage, _, _>(p, |p| async move {
                page::read(state.identity(&p.identity)?, &p).await
            })
            .await
        }
        method::CardLink::NAME => {
            call::<method::CardLink, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                link::link(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardUnlink::NAME => {
            call::<method::CardUnlink, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                link::unlink(state, state.identity(&p.identity)?, p.card).await
            })
            .await
        }
        method::CardSync::NAME => {
            call::<method::CardSync, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                link::sync(state, state.identity(&p.identity)?, p.card).await
            })
            .await
        }
        method::CardMigrate::NAME => {
            call::<method::CardMigrate, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                migrate::run(state, state.identity(&p.identity)?, p).await
            })
            .await
        }
        method::CardExport::NAME => {
            call::<method::CardExport, _, _>(p, |p| async move {
                export::export(state, state.identity(&p.identity)?, &p).await
            })
            .await
        }
        method::CardRestore::NAME => {
            call::<method::CardRestore, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                export::restore(state.identity(&p.identity)?, p).await
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

fn not_found(card: u64) -> ErrorObject {
    ErrorObject::new(code::NOT_FOUND, format!("no card C-{card}"))
}

async fn get(state: &State, served: &Served, card: u64) -> Result<CardRow, ErrorObject> {
    if i64::try_from(card).is_err() {
        return Err(not_found(card));
    }
    let reader = served.store.reader();
    if let Some(row) = reader.card(card).await.map_err(failed)? {
        return Ok(row);
    }
    // Mutant (`mutant_api_card_other_identity`): look up a missing card in every identity's store.
    if bosun_mutant::mutant!("mutant_api_card_other_identity") {
        for other in state.identities.values() {
            if let Some(row) = other.store.reader().card(card).await.map_err(failed)? {
                return Ok(row);
            }
        }
    }
    Err(not_found(card))
}

fn in_flight(column: CardColumn) -> bool {
    matches!(column, CardColumn::InProgress | CardColumn::Verify)
}

fn repo_of(repo: &str) -> Option<&str> {
    (!repo.is_empty()).then_some(repo)
}

fn placement(card: u64, repo: &str, warnings: Vec<LintFinding>) -> CardPlacement {
    CardPlacement {
        card,
        item: repo_of(repo).map(|repo| item_id(repo, card)),
        warnings,
    }
}

async fn change(served: &Served, card: u64, batch: Vec<Write>) -> Result<CardChanged, ErrorObject> {
    served.store.writer().write(batch).await.map_err(|error| {
        if matches!(
            error,
            bosun_store::Error::CardRankConflict
                | bosun_store::Error::CardPlaceConflict(_)
                | bosun_store::Error::CardArchiveConflict
        ) {
            ErrorObject::new(code::CONFLICT, error.to_string())
        } else {
            failed(error)
        }
    })?;
    Ok(CardChanged { card })
}

/// Browser retries can reuse a namespaced card key. The store serializes concurrent creates.
pub(crate) async fn create(
    state: &State,
    p: CardNewParams,
    request_key: Option<String>,
) -> Result<CardPlacement, ErrorObject> {
    state.control.authorize(&p.operator)?;
    let served = state.identity(&p.identity)?;
    if let Some(key) = &request_key
        && let Some(row) = served
            .store
            .reader()
            .card_by_key(key)
            .await
            .map_err(failed)?
    {
        return Ok(placement(row.id, &row.repo, Vec::new()));
    }
    let column = Column::from_name(&p.column)
        .filter(|c| matches!(c, Column::Backlog | Column::Ready))
        .ok_or_else(|| ErrorObject::new(code::INVALID_PARAMS, "choose Backlog or Ready"))?;
    if column == Column::Backlog
        && let Some(repo) = &p.repo
    {
        repo_named(state, served, repo)?;
    }
    let repo = p.repo.unwrap_or_default();
    let mut batch = Vec::new();
    let warnings = if column == Column::Ready {
        let candidate = Card {
            // Only stored cards have numbers. The lint resolves blockers against those cards.
            id: bosun_queue::ItemId(0),
            title: p.title.clone(),
            body: p.body.clone(),
            labels: p.labels.clone(),
            column,
            draft: false,
            closed: false,
            comments: Vec::new(),
            blocked_by: Vec::new(),
        };
        ready(state, served, &repo, candidate, &mut batch).await?
    } else {
        Vec::new()
    };
    let key = if let Some(key) = request_key {
        key
    } else {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(failed)?;
        let mut key = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(key, "{byte:02x}");
        }
        key
    };
    batch.push(Write::CardCreated(NewCard {
        key: key.clone(),
        id: None,
        repo: repo.clone(),
        title: p.title,
        body: p.body,
        column: store_column(column),
        labels: p.labels,
        origin: CardOrigin::User,
        origin_key: None,
        actor: CardActor::User,
        at_ms: now_ms(),
    }));
    let _issue_guard = if let Some(issue) = p.issue {
        let guard = served.issue_writes.lock().await;
        let cached = link::read_for_link(served, &repo, &issue).await?;
        batch.extend(link::writes(
            bosun_store::CardLinkTarget::Key(key.clone()),
            cached,
            p.role,
        ));
        Some(guard)
    } else {
        None
    };
    served.store.writer().write(batch).await.map_err(failed)?;
    let row = served
        .store
        .reader()
        .card_by_key(&key)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the created card could not be read"))?;
    Ok(placement(row.id, &row.repo, warnings))
}

async fn edit(
    state: &State,
    served: &Served,
    p: CardEditParams,
) -> Result<CardEdited, ErrorObject> {
    let row = get(state, served, p.card).await?;
    if let Some(repo) = p.repo.as_ref().filter(|repo| **repo != row.repo) {
        if row.column != CardColumn::Backlog {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "the repository can change only in Backlog",
            ));
        }
        repo_named(state, served, repo)?;
    }
    let edit_pending = in_flight(row.column);
    change(
        served,
        p.card,
        vec![
            Write::CardUnchanged(Box::new(row)),
            Write::CardEdited {
                card: p.card,
                title: p.title,
                body: p.body,
                labels: p.labels,
                repo: p.repo,
                actor: CardActor::User,
                at_ms: now_ms(),
            },
        ],
    )
    .await?;
    Ok(CardEdited {
        card: p.card,
        edit_pending,
    })
}

async fn move_card(
    state: &State,
    served: &Served,
    p: CardMoveParams,
) -> Result<CardPlacement, ErrorObject> {
    let row = get(state, served, p.card).await?;
    let column = Column::from_name(&p.column)
        .filter(|c| {
            // Mutant (`mutant_api_card_daemon_column`): the user may choose any column.
            bosun_mutant::mutant!("mutant_api_card_daemon_column")
                || matches!(c, Column::Backlog | Column::Ready | Column::Done)
        })
        .ok_or_else(|| ErrorObject::new(code::INVALID_PARAMS, "choose Backlog, Ready or Done"))?;
    let repo = row.repo.clone();
    let mut batch = Vec::new();
    // Mutant (`mutant_api_card_ready_unlinted`): move the card to Ready without static lint.
    let warnings =
        if column == Column::Ready && !bosun_mutant::mutant!("mutant_api_card_ready_unlinted") {
            let mut candidate = queue_card(row.clone());
            candidate.column = Column::Ready;
            ready(state, served, &repo, candidate, &mut batch).await?
        } else {
            Vec::new()
        };
    let column = store_column(column);
    let moved = row.column != column;
    batch.push(Write::CardUnchanged(Box::new(row)));
    if moved {
        batch.push(Write::CardMoved {
            card: p.card,
            column,
            note: None,
            actor: CardActor::User,
            at_ms: now_ms(),
        });
    }
    change(served, p.card, batch).await?;
    Ok(placement(p.card, &repo, warnings))
}

/// Check the proposed Ready card and carry its blocker checks into the writer transaction.
fn ready_board(
    state: &State,
    served: &Served,
    repo: &str,
) -> Result<(String, Repo, crate::executor::board::Shared), ErrorObject> {
    if repo.is_empty() {
        return Err(failed("the card has no repository"));
    }
    let (name, config) = repo_named(state, served, repo)?;
    if !matches!(config.queue, Some(bosun_config::Queue::Board)) {
        return Err(failed(format!(
            "repository {repo:?} needs a queue of kind board"
        )));
    }
    Ok((name, config, board_of(served, repo).map_err(failed)?))
}

async fn ready(
    state: &State,
    served: &Served,
    repo: &str,
    candidate: Card,
    batch: &mut Vec<Write>,
) -> Result<Vec<LintFinding>, ErrorObject> {
    let (name, config, board) = ready_board(state, served, repo)?;
    let on_board = blocking(move || {
        board
            .poll(None)
            .map(|changes| changes.cards.into_iter().map(|card| card.id.0).collect())
    })
    .await
    .map_err(failed)?;
    let lint = lint_card(served, name, config, candidate, on_board).await;
    let findings = static_findings(&lint);
    if !lint.claimable() {
        return Err(ErrorObject {
            code: code::FAILED,
            message: "the card failed static lint".to_owned(),
            data: Some(result(&findings)?),
        });
    }
    if let Some(contract) = lint.contract {
        batch.extend(
            contract
                .blocked_by
                .into_iter()
                .map(|id| Write::CardOnBoard {
                    card: id.0,
                    repo: repo.to_owned(),
                }),
        );
    }
    Ok(findings)
}

async fn rank(
    state: &State,
    served: &Served,
    p: CardRankParams,
) -> Result<CardChanged, ErrorObject> {
    if p.guard.is_none() {
        get(state, served, p.card).await?;
        if let Some(before) = p.before {
            get(state, served, before).await?;
        }
    } else if p.before.is_some() {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            "choose before or guard",
        ));
    }
    change(
        served,
        p.card,
        vec![Write::CardRanked {
            card: p.card,
            before: p.before,
            guard: p.guard.map(|guard| bosun_store::CardRankGuard {
                column: match guard.column {
                    CardRankColumn::Backlog => CardColumn::Backlog,
                    CardRankColumn::Ready => CardColumn::Ready,
                },
                anchor: guard.anchor,
                after: guard.position == CardRankPosition::After,
            }),
            actor: CardActor::User,
            at_ms: now_ms(),
        }],
    )
    .await
}

async fn archive(
    state: &State,
    served: &Served,
    p: CardArchiveParams,
) -> Result<CardChanged, ErrorObject> {
    if let Some(guard) = p.guard {
        return change(
            served,
            p.card,
            vec![Write::CardArchiveObserved {
                identity: served.name.clone(),
                card: p.card,
                archived: p.archived,
                guard,
                at_ms: now_ms(),
            }],
        )
        .await;
    }
    let row = get(state, served, p.card).await?;
    if in_flight(row.column) {
        return Err(failed(
            "a card in In progress or Verify cannot be archived or restored",
        ));
    }
    change(
        served,
        p.card,
        vec![
            Write::CardUnchanged(Box::new(row)),
            Write::CardArchived {
                card: p.card,
                archived: p.archived,
                actor: CardActor::User,
                at_ms: now_ms(),
            },
        ],
    )
    .await
}

fn list_row(row: &CardRow, issue: Option<String>) -> CardListRow {
    CardListRow {
        card: row.id,
        repo: repo_of(&row.repo).map(str::to_owned),
        title: row.title.clone(),
        column: queue_column(row.column).name().to_owned(),
        labels: row.labels.clone(),
        rank: row.rank,
        issue,
    }
}

fn direct_dependencies(body: &str) -> impl Iterator<Item = u64> {
    Contract::parse(body)
        .map_or_default(|contract| contract.blocked_by)
        .into_iter()
        .map(|id| id.0)
}

async fn show(served: &Served, row: CardRow, guard: String) -> Result<CardDetail, ErrorObject> {
    let reader = served.store.reader();
    let item = repo_of(&row.repo).map(|repo| item_id(repo, row.id));
    let stored = match &item {
        Some(item) => reader
            .item(&bosun_core::ItemId::new(item))
            .await
            .map_err(failed)?,
        None => None,
    };
    let state = stored
        .as_ref()
        .map(|stored| stored.item.state.as_str().to_owned());
    let run = if let Some(stored) = stored {
        let attempt = stored
            .item
            .attempt
            .as_ref()
            .map_or(0, |attempt| attempt.number);
        let last_verdict = reader
            .latest_verdict_result(&stored.item.id)
            .await
            .map_err(failed)?
            .map(|(attempt, result)| CardVerdictSummary {
                attempt,
                result: result
                    .map_or("running", crate::events::run_result_name)
                    .to_owned(),
            });
        Some(CardRunSummary {
            attempt,
            needs_you_reason: match stored.item.state {
                state @ bosun_core::State::NeedsYou(_) => crate::events::reason_of(state),
                _ => None,
            },
            last_verdict,
        })
    } else {
        None
    };
    let events = reader.card_events(row.id).await.map_err(failed)?;
    let migrated_from = events
        .iter()
        .find_map(bosun_store::CardEventRow::migrated_from);
    let history = events
        .into_iter()
        .map(|e| CardHistoryEntry {
            id: e.id,
            kind: e.kind.as_str().to_owned(),
            actor: e.actor.as_str().to_owned(),
            detail_json: e.detail_json,
            at_ms: e.at_ms,
        })
        .collect();
    let blocked_by = direct_dependencies(&row.body).collect();
    let link = link::detail(served, row.id).await?;
    let summary = list_row(&row, link.as_ref().map(|link| link.issue.clone()));
    let mut journal = Vec::new();
    let mut daemon_comments = Vec::new();
    for comment in row.comments {
        if let Some(key) = comment.key {
            let body = marker::without(&key, &comment.body).to_owned();
            daemon_comments.push(CardDaemonComment { key, body });
        } else {
            journal.push(CardJournalEntry {
                id: comment.id,
                author: comment.author,
                body: comment.body,
                created_ms: comment.created_ms,
                updated_ms: comment.updated_ms,
            });
        }
    }
    Ok(CardDetail {
        row: summary,
        link,
        body: row.body,
        item,
        state,
        run,
        note: row.note,
        origin: row.origin.as_str().to_owned(),
        origin_key: row.origin_key,
        migrated_from,
        revision: row.revision,
        placement_guard: Some(guard),
        created_ms: row.created_ms,
        updated_ms: row.updated_ms,
        closed_ms: row.closed_ms,
        archived_ms: row.archived_ms,
        journal,
        daemon_comments,
        history,
        blocked_by,
    })
}

async fn list(served: &Served, p: &CardListParams) -> Result<CardList, ErrorObject> {
    let column = p
        .column
        .as_deref()
        .map(|name| {
            Column::from_name(name).map(store_column).ok_or_else(|| {
                ErrorObject::new(code::INVALID_PARAMS, format!("unknown column {name:?}"))
            })
        })
        .transpose()?;
    let reader = served.store.reader();
    let filter = p
        .issue
        .as_deref()
        .map(|value| link::list_reference(served, value))
        .transpose()?;
    let rows = reader
        .cards(p.repo.as_deref(), p.archived)
        .await
        .map_err(failed)?;
    let links = reader.card_issue_refs().await.map_err(failed)?;
    let rows = rows
        .iter()
        .filter(|row| column.is_none_or(|column| row.column == column));
    if let Some(issue) = filter {
        let linked = reader.issue_cards(&issue).await.map_err(failed)?;
        let done = linked
            .values()
            .filter(|&&column| column == CardColumn::Done)
            .count();
        let cards = rows
            .filter(|row| linked.contains_key(&row.id))
            .map(|row| list_row(row, links.get(&row.id).map(bosun_store::IssueRef::url)))
            .collect();
        return Ok(CardList::Issue {
            cards,
            done,
            total: linked.len(),
        });
    }
    Ok(CardList::Rows(
        rows.map(|row| list_row(row, links.get(&row.id).map(bosun_store::IssueRef::url)))
            .collect(),
    ))
}
