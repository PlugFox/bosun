//! The `queue.*` methods (#4, #5, #70): each board as the Queue tab shows it, and the lint and
//! effective settings of one card.
//!
//! The board is read through the backend the loop reads (#111: the repository's
//! [`crate::executor::board::Board`]), so the answer is the board now, not the loop's last poll.
//! Only the repositories of the identity the request names are read (#2, rule 4): their boards
//! and their items live in that identity's configuration and store only.
//!
//! The loop and the API run the same [card lint][provider::card_lint], including provider
//! refusals. Programs resolve through the repository's verdict shell in its checkout, and
//! `blocked-by` targets must be on the board.
//! It runs on the blocking pool, as the loop's does.

use std::collections::{BTreeMap, BTreeSet};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CardView, ColumnView, ExplainResult, LintFinding, LintParams, LintResult, Method, QueueView,
    RepoQueue, SettingView, method,
};
use bosun_config::{
    Budget, Identity, Repo,
    settings::{Picked, Settings, Source},
};
use bosun_queue::{Card, Column, Lint, OPERATOR_AUTHOR, Snapshot};
use bosun_store::StoredItem;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::api::{call, failed};
use crate::executor::board::Shared;
use crate::executor::{provider, settings_place, static_lint};
use crate::overview::queue_kind;
use crate::state::{Served, State};

/// A configured repository: its name and configuration.
type NamedRepo = (String, Repo);

/// The repositories a request of `served`'s identity may read now: its own.
fn repos_of(state: &State, served: &Served) -> Vec<NamedRepo> {
    if bosun_mutant::mutant!("mutant_api_queue_other_identity") {
        // Mutant: the repositories of every identity the daemon serves.
        let _ = served;
        return state
            .identities
            .values()
            .flat_map(|s| s.repos.snapshot().list.clone())
            .collect();
    }
    served.repos.snapshot().list.clone()
}

/// The repository `name` of `served`'s identity; refused when it has none of that name.
pub(crate) fn repo_named(
    state: &State,
    served: &Served,
    name: &str,
) -> Result<NamedRepo, ErrorObject> {
    repos_of(state, served)
        .into_iter()
        .find(|(n, _)| n == name)
        .ok_or_else(|| {
            ErrorObject::new(
                code::INVALID_PARAMS,
                format!("identity {} has no repository named {name:?}", served.name),
            )
        })
}

/// The `queue.*` methods.
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    match name {
        method::QueueGet::NAME => {
            call::<method::QueueGet, _, _>(p, |p| async move {
                let served = state.identity(&p.identity)?;
                let repos = match &p.repo {
                    Some(name) => vec![repo_named(state, served, name)?],
                    None => repos_of(state, served),
                };
                let items = served.store.reader().items(false).await.map_err(failed)?;
                let mut out = Vec::new();
                for named in repos {
                    out.push(repo_queue(state, served, &named, &items).await);
                }
                Ok(QueueView {
                    identity: served.name.clone(),
                    repos: out,
                })
            })
            .await
        }
        method::QueueLint::NAME => {
            call::<method::QueueLint, _, _>(p, |p| async move {
                let lint = read_card_lint(state, &p).await?;
                Ok(LintResult {
                    card: p.card,
                    item: item_id(&p.repo, p.card),
                    repo: p.repo,
                    claimable: lint.claimable,
                    findings: lint.findings,
                })
            })
            .await
        }
        method::QueueExplain::NAME => {
            call::<method::QueueExplain, _, _>(p, |p| async move {
                let lint = read_card_lint(state, &p).await?;
                let settings = lint
                    .settings
                    .map_or_else(Vec::new, |settings| explain_settings(state, &p, &settings));
                Ok(ExplainResult {
                    card: p.card,
                    item: item_id(&p.repo, p.card),
                    repo: p.repo,
                    claimable: lint.claimable,
                    findings: lint.findings,
                    settings,
                })
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

fn explain_settings(state: &State, p: &LintParams, settings: &Settings) -> Vec<SettingView> {
    let mut rows = settings.rows();
    if !settings.has_configured_fallback() {
        rows.retain(|(key, _, _)| *key != "fallback");
    }
    if settings.candidates.len() > 1 {
        let now = crate::executor::now_ms();
        let choice = settings.choose(&|candidate| {
            provider::is_free(
                &state.control,
                &p.identity,
                &p.repo,
                &candidate.provider,
                now,
            )
        });
        // Mutant (`mutant_explain_runs_now_first`): the explanation always names the first.
        let index = if bosun_mutant::mutant!("mutant_explain_runs_now_first") {
            0
        } else {
            choice.index
        };
        let candidate = &settings.candidates[index];
        let label = candidate
            .preset
            .as_deref()
            .expect("the candidate has a preset");
        let model = candidate.model.as_deref().expect("the preset has a model");
        let value = format!("{label} ({}, {model})", candidate.provider);
        let source = if choice.held.len() == settings.candidates.len() {
            "every candidate's account is held".to_owned()
        } else if choice.held.is_empty() {
            let source = &settings.preset.as_ref().expect("the primary preset").source;
            match source {
                Source::Preset {
                    picked: Picked::Label,
                    ..
                } => "the card's preset".to_owned(),
                source => source.to_string(),
            }
        } else {
            "the first candidate whose account is free".to_owned()
        };
        let fallback = rows
            .iter()
            .position(|(key, _, _)| *key == "fallback")
            .expect("the fallback row");
        rows.insert(fallback + 1, ("runs-now", Some(value), source));
    }
    rows.into_iter()
        .map(|(key, value, source)| SettingView {
            key: key.to_owned(),
            value,
            // Mutant (`mutant_explain_sources_dropped`): the API drops every source.
            source: if bosun_mutant::mutant!("mutant_explain_sources_dropped") {
                String::new()
            } else {
                source
            },
        })
        .collect()
}

/// The item id of card `card` of repository `repo`, as the loop gives it.
pub(crate) fn item_id(repo: &str, card: u64) -> String {
    format!("{repo}#{card}")
}

/// The board of `served`'s repository `name`: the one its loop reads and writes (#111).
pub(crate) fn board_of(served: &Served, name: &str) -> Result<Shared, String> {
    match served.repos.snapshot().boards.get(name) {
        Some(Ok(board)) => Ok(board.queue.clone()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("the repository has no queue".to_owned()),
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(value) => value,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// The static lint used when placing a candidate card in Ready on the identity's own board.
pub(crate) async fn lint_card(
    served: &Served,
    name: String,
    admitted: Repo,
    card: Card,
    on_board: BTreeSet<u64>,
) -> Lint {
    let (repo, identity, budget) = served.lint_config(&name, &admitted);
    let resources = crate::executor::lint_resources(&repo, &served.resources);
    blocking(move || {
        let place = lint_place(&name, &repo, &identity, &budget);
        static_lint(&card, place.settings, &on_board, &resources)
    })
    .await
}

/// Reads and lints a card in any column against the current contents of its board.
async fn read_card_lint(state: &State, p: &LintParams) -> Result<provider::CardLint, ErrorObject> {
    let served = state.identity(&p.identity)?;
    let (name, admitted) = repo_named(state, served, &p.repo)?;
    let board = board_of(served, &name).map_err(|e| ErrorObject::new(code::FAILED, e))?;
    let id = bosun_queue::ItemId(p.card);
    let (repo, identity, budget) = served.lint_config(&name, &admitted);
    let resources = crate::executor::lint_resources(&repo, &served.resources);
    let runners = state.runners.clone();
    blocking(move || {
        let changes = board.poll(None).map_err(failed)?;
        let card = changes.card(id).ok_or_else(|| {
            ErrorObject::new(
                code::NOT_FOUND,
                format!("repository {name} has no card {}", id.0),
            )
        })?;
        let on_board = changes.cards.iter().map(|c| c.id.0).collect();
        let place = lint_place(&name, &repo, &identity, &budget);
        Ok(check_card(card, place, &on_board, &resources, &runners))
    })
    .await
}

pub(crate) fn lint_place<'a>(
    name: &'a str,
    repo: &'a Repo,
    identity: &'a Identity,
    budget: &'a Budget,
) -> provider::Place<'a> {
    provider::Place {
        settings: settings_place(
            name,
            repo,
            &identity.presets,
            identity.default_preset.as_deref(),
            budget,
        ),
        has_codex_home: identity.codex_home.is_some(),
    }
}

fn check_card(
    card: &Card,
    place: provider::Place<'_>,
    on_board: &BTreeSet<u64>,
    resources: &BTreeSet<String>,
    runners: &provider::Runners,
) -> provider::CardLint {
    let lint = static_lint(card, place.settings, on_board, resources);
    let mut checked = provider::card_lint(card, &lint, place, runners);
    // Mutant (`mutant_lint_api_skips_provider_refusal`): the API reports only the static lint.
    if bosun_mutant::mutant!("mutant_lint_api_skips_provider_refusal") {
        checked.findings.truncate(lint.findings.len());
        checked.claimable = lint.claimable();
    }
    checked
}

/// The board of one repository, with what the store and the lint say of each card.
async fn repo_queue(
    state: &State,
    served: &Served,
    (name, repo): &NamedRepo,
    items: &[StoredItem],
) -> RepoQueue {
    let mut view = RepoQueue {
        repo: name.clone(),
        queue: queue_kind(repo.queue.as_ref()).to_owned(),
        hash: None,
        error: None,
        columns: Vec::new(),
    };
    let board = match board_of(served, name) {
        Ok(board) => board,
        Err(e) => {
            view.error = Some(e);
            return view;
        }
    };
    let changes = match blocking(move || board.poll(None)).await {
        Ok(changes) => changes,
        Err(e) => {
            view.error = Some(e.to_string());
            return view;
        }
    };
    view.hash = Some(text_hash(changes.cursor.as_str()));
    let stored: BTreeMap<&str, &StoredItem> = items
        .iter()
        .filter(|i| crate::executor::of_repo(i, name, repo))
        .map(|i| (i.item.id.0.as_str(), i))
        .collect();
    let on_board: BTreeSet<u64> = changes.cards.iter().map(|c| c.id.0).collect();
    let ready: Vec<Card> = changes
        .cards
        .iter()
        .filter(|c| c.column == Column::Ready)
        .cloned()
        .collect();
    let (lint_repo, identity, budget) = served.lint_config(name, repo);
    let lint_repo_name = name.clone();
    let resources = crate::executor::lint_resources(&lint_repo, &served.resources);
    let runners = state.runners.clone();
    let lints: BTreeMap<u64, Vec<LintFinding>> = blocking(move || {
        let place = lint_place(&lint_repo_name, &lint_repo, &identity, &budget);
        ready
            .iter()
            .map(|card| {
                (
                    card.id.0,
                    check_card(card, place, &on_board, &resources, &runners).findings,
                )
            })
            .collect()
    })
    .await;
    // The cards the loop's last plan left waiting on open blockers (#5).
    let waiting: BTreeMap<String, Vec<String>> = state
        .blockers
        .of(name)
        .into_iter()
        .map(|b| {
            (
                b.item.to_string(),
                b.open.iter().map(ToString::to_string).collect(),
            )
        })
        .collect();
    for column in Column::ALL {
        let cards = changes
            .cards
            .iter()
            .filter(|c| c.column == column)
            .map(|card| {
                let item = item_id(name, card.id.0);
                let known = stored.get(item.as_str()).copied();
                CardView {
                    card: card.id.0,
                    title: card.title.clone(),
                    labels: card.labels.clone(),
                    draft: card.draft,
                    state: known.map(|i| i.item.state.as_str().to_owned()),
                    snapshot_hash: known.and_then(|i| i.snapshot_hash.clone()),
                    edit_pending: known.is_some_and(|i| edit_pending(served, card, i)),
                    lint: lints.get(&card.id.0).cloned().unwrap_or_default(),
                    waiting_on: waiting.get(item.as_str()).cloned().unwrap_or_default(),
                    item,
                }
            })
            .collect();
        view.columns.push(ColumnView {
            column: column.name().to_owned(),
            cards,
        });
    }
    view
}

/// Whether `card` differs from the snapshot its item runs from: the snapshot it would be
/// claimed with now has another hash. Only an item the daemon still owns has an edit waiting.
fn edit_pending(served: &Served, card: &Card, item: &StoredItem) -> bool {
    let owned = item.item.state.is_active() || item.item.state.as_str() == "needs_you";
    let Some(stored) = item.snapshot_hash.as_deref().filter(|_| owned) else {
        return false;
    };
    // The claim inlines the operator's journal and comments by logins on the allowlist (#2).
    let now = Snapshot::take(card, |c| {
        c.key.is_none()
            && (c.author == OPERATOR_AUTHOR
                || served
                    .author_allowlist
                    .contains(&c.author.to_ascii_lowercase()))
    });
    now.map_or(true, |snapshot| snapshot.hash != stored)
}

/// The board's hash as `queue_changed` carries it: the loop's `text_hash` of the poll's cursor.
fn text_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..8].iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}
