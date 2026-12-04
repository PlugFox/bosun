//! Read-only admission details for one observed placement into Ready.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CardPlaceParams, CardPlaceSource, CardPlaceTarget, CardRankColumn, CardReadyPreview,
    CardReadyPreviewParams, Wide,
};
use bosun_config::LandingMode;
use bosun_core::ItemId;
use bosun_queue::{Card, Column};
use bosun_store::{CardColumn, PrState};
use serde_json::json;

use super::place::{observe, source_column};
use super::{blocking, failed, queue_card, ready_board};
use crate::board::{item_id, lint_place};
use crate::executor::{lint_resources, provider, pulls::waits_for_merge, static_lint};
use crate::state::{Served, State};

const REASON_LIMIT: usize = 6;
const MESSAGE_LIMIT: usize = 280;

fn stale() -> ErrorObject {
    ErrorObject::new(
        code::CONFLICT,
        "The card, anchor or settings changed. Refresh the board and preview the move again.",
    )
}

fn guard(
    state: &State,
    served: &Served,
    p: &CardReadyPreviewParams,
    revision: u64,
    file_revision: Option<&str>,
) -> String {
    let scope = json!([state.started_ms, served.boot, revision, file_revision, p]);
    state
        .control
        .sign_ready_preview(scope.to_string().as_bytes())
}

pub(super) fn confirm(
    state: &State,
    served: &Served,
    p: &CardPlaceParams,
    observed: &str,
    revision: u64,
    file_revision: Option<&str>,
) -> Result<(), ErrorObject> {
    let scope = CardReadyPreviewParams {
        identity: p.identity.clone(),
        card: p.card,
        source: p.source,
        source_guard: p.source_guard.clone(),
        target: p.target.clone(),
    };
    // Mutant (`mutant_more_ready_preview_confirms_stale_input`): ignore the preview observation.
    if !bosun_mutant::mutant!("mutant_more_ready_preview_confirms_stale_input")
        && (p.column != CardRankColumn::Ready
            || p.source == CardPlaceSource::Ready
            || observed != guard(state, served, &scope, revision, file_revision))
    {
        return Err(stale());
    }
    Ok(())
}

async fn observed_candidate(
    served: &Served,
    p: &CardReadyPreviewParams,
) -> Result<(String, Card), ErrorObject> {
    if p.source == CardPlaceSource::Ready {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            "preview a card entering Ready",
        ));
    }
    let (row, observed) = observe(served, p.card).await?;
    if row.column != source_column(p.source)
        || observed != p.source_guard
        || row.archived_ms.is_some()
        || row.closed_ms.is_some()
    {
        return Err(stale());
    }
    if let CardPlaceTarget::Before { anchor, guard } | CardPlaceTarget::After { anchor, guard } =
        &p.target
    {
        let (row, observed) = observe(served, *anchor).await?;
        if *anchor == p.card
            || row.column != CardColumn::Ready
            || &observed != guard
            || row.archived_ms.is_some()
            || row.closed_ms.is_some()
        {
            return Err(stale());
        }
    }
    let repo = row.repo.clone();
    let mut candidate = queue_card(row);
    candidate.column = Column::Ready;
    Ok((repo, candidate))
}

pub(crate) async fn read(
    state: &State,
    p: CardReadyPreviewParams,
    file_revision: Option<&str>,
) -> Result<CardReadyPreview, ErrorObject> {
    let served = state.identity(&p.identity)?;
    let revision = *served.settings_revision.read().await;
    let (repo, candidate) = observed_candidate(served, &p).await?;
    let title = candidate.title.clone();
    let (name, admitted, board) = ready_board(state, served, &repo)?;
    let (config, identity, budget) = served.lint_config(&name, &admitted);
    let pull_requests = config.landing.mode == LandingMode::Pr;
    let resources = lint_resources(&config, &served.resources);
    let runners = state.runners.clone();
    let (mut lint, dependencies) = blocking(move || {
        let on_board = board
            .poll(None)?
            .cards
            .into_iter()
            .map(|card| card.id.0)
            .collect();
        let place = lint_place(&name, &config, &identity, &budget);
        let mut lint = static_lint(&candidate, place.settings, &on_board, &resources);
        // Mutant (`mutant_more_ready_preview_ignores_card_budget`): resolve caps without the card's budget.
        if bosun_mutant::mutant!("mutant_more_ready_preview_ignores_card_budget")
            && let Some(contract) = &mut lint.contract
        {
            contract.budget = bosun_queue::Budget::default();
        }
        let dependencies = lint.contract.as_ref().map_or_else(
            || candidate.blocked_by.clone(),
            |contract| candidate.blockers(contract),
        );
        Ok::<_, bosun_queue::QueueError>((
            provider::card_lint(&candidate, &lint, place, &runners),
            dependencies,
        ))
    })
    .await
    .map_err(failed)?;

    let mut reasons_truncated =
        lint.findings.len() > REASON_LIMIT || dependencies.len() > REASON_LIMIT;
    lint.findings.truncate(REASON_LIMIT);
    for finding in &mut lint.findings {
        if let Some((offset, _)) = finding.message.char_indices().nth(MESSAGE_LIMIT) {
            finding.message.truncate(offset);
            finding.message.push('…');
            reasons_truncated = true;
        }
    }
    let unresolved_dependencies = unresolved(served, &repo, pull_requests, dependencies).await?;
    if revision != *served.settings_revision.read().await {
        return Err(stale());
    }
    let settings = lint.settings;
    let primary = settings.as_ref().and_then(|s| s.candidates.first());
    Ok(CardReadyPreview {
        card: p.card,
        title,
        repo,
        guard: guard(state, served, &p, revision, file_revision),
        preset: primary.and_then(|c| c.preset.clone()),
        provider: primary.map(|c| c.provider.clone()),
        model: primary.and_then(|c| c.model.clone()),
        effort: primary.and_then(|c| c.effort.clone()),
        wall_seconds: settings
            .as_ref()
            .and_then(|s| s.budget_wall.value)
            .map(|d| Wide(d.as_secs())),
        token_eqv: settings.and_then(|s| s.budget_eqv.value).map(Wide),
        findings: lint.findings,
        unresolved_dependencies,
        reasons_truncated,
    })
}

async fn unresolved(
    served: &Served,
    repo: &str,
    pull_requests: bool,
    dependencies: Vec<bosun_queue::ItemId>,
) -> Result<Vec<u64>, ErrorObject> {
    use bosun_core::State::Done;

    let reader = served.store.reader();
    let mut unresolved = Vec::new();
    for id in dependencies.into_iter().take(REASON_LIMIT) {
        let item = ItemId::new(item_id(repo, id.0));
        let stored = reader.item(&item).await.map_err(failed)?;
        let satisfied = if let Some(state @ Done(_)) = stored.map(|stored| stored.item.state) {
            let open = pull_requests
                && reader
                    .landing(&item)
                    .await
                    .map_err(failed)?
                    .is_some_and(|landing| landing.pr_state == Some(PrState::Open));
            !waits_for_merge(state, open)
        } else {
            false
        };
        if !satisfied {
            unresolved.push(id.0);
        }
    }
    Ok(unresolved)
}
