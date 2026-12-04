//! Read-only routing previews and retained outbound delivery for a served repository.

use bosun_api::notify::{EVENTS, NOTIFICATION_HISTORY_LIMIT, REPO_BATCH_RESULT};
use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    NotificationHistory, NotificationHistoryEntry, NotificationHistoryOutcome as Outcome,
    NotificationHistoryReference as Reference, NotificationRoute,
    NotificationRouteState as RouteState, NotificationRoutingPreview, Wide, method,
};
use bosun_config::{Config, Repo};
use serde_json::Value;

use crate::{
    api, executor,
    state::{Served, State},
};

fn served_repo<'a>(
    served: &Served,
    active: &'a Config,
    name: &str,
) -> Result<&'a Repo, ErrorObject> {
    let admitted = served.repos.snapshot();
    active
        .repos
        .get(name)
        .filter(|repo| {
            repo.identity == served.name
                && admitted.list.iter().any(|(admitted_name, bound)| {
                    admitted_name == name
                        && bound.identity == repo.identity
                        && bound.key == repo.key
                })
        })
        .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, "repository is unavailable"))
}

pub(super) async fn preview(state: &State, params: Value) -> Result<Value, ErrorObject> {
    let p = api::params::<method::NotificationRoutingPreview>(params).map_err(|_| {
        ErrorObject::new(
            code::INVALID_PARAMS,
            "identity, repository and event are required",
        )
    })?;
    if !EVENTS.contains(&p.event.as_str()) {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            "unknown notification event",
        ));
    }
    let served = state
        .identity(&p.identity)
        .map_err(|_| ErrorObject::new(code::UNKNOWN_IDENTITY, "identity is unavailable"))?;
    let active = served.config_snapshot();
    let repo = served_repo(served, &active, &p.repo)?;

    // Mutant (`mutant_expand_routes_ignore_repo_opt_in`): a subscription is enough for batch results.
    let repo_opted_out = p.event == REPO_BATCH_RESULT
        && !bosun_mutant::mutant!("mutant_expand_routes_ignore_repo_opt_in")
        && executor::exact_batch_recipe(repo).is_none();
    let reader = served.store.reader();
    let mut channels = Vec::new();
    for row in reader
        .channel_routes(&p.event)
        .await
        .map_err(|_| api::failed("notification routes could not be read"))?
    {
        let route_state = if !row.subscribed {
            RouteState::NotSubscribed
        } else if repo_opted_out {
            RouteState::RepoOptedOut
        } else if served
            .notify
            .present(row.secret_entry.clone())
            .await
            .map_err(|_| api::failed("notification credential presence could not be read"))?
        {
            RouteState::Eligible
        } else {
            RouteState::MissingCredential
        };
        let hold = if route_state == RouteState::Eligible {
            served.notify.delivery_hold(&row, executor::now_ms())
        } else {
            None
        };
        channels.push(NotificationRoute {
            name: row.name,
            kind: row.kind,
            state: route_state,
            hold,
        });
    }
    let mut view = api::result(&NotificationRoutingPreview {
        identity: p.identity,
        repo: p.repo,
        event: p.event,
        channels,
    })?;
    // Mutant (`mutant_expand_routes_return_channel_params`): expose raw destination parameters.
    if bosun_mutant::mutant!("mutant_expand_routes_return_channel_params") {
        let routes = view["channels"]
            .as_array_mut()
            .expect("routes serialize as an array");
        for row in reader
            .channels()
            .await
            .map_err(|_| api::failed("notification channels could not be read"))?
        {
            if let Some(route) = routes.iter_mut().find(|route| route["name"] == row.name) {
                route["params"] = api::result(&row.params)?;
            }
        }
    }
    Ok(view)
}

pub(super) async fn history(state: &State, params: Value) -> Result<Value, ErrorObject> {
    let p = api::params::<method::NotificationHistory>(params).map_err(|_| {
        ErrorObject::new(code::INVALID_PARAMS, "identity and repository are required")
    })?;
    let served = state
        .identity(&p.identity)
        .map_err(|_| ErrorObject::new(code::UNKNOWN_IDENTITY, "identity is unavailable"))?;
    served_repo(served, &served.config_snapshot(), &p.repo)?;
    let rows = served
        .store
        .reader()
        .notification_history(&p.repo, EVENTS, NOTIFICATION_HISTORY_LIMIT)
        .await
        .map_err(|_| api::failed("notification history could not be read"))?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let outcome = if row.sent_ms.is_some() {
            Outcome::Sent
        } else if row.dropped_ms.is_some() {
            Outcome::Suppressed
        } else {
            Outcome::Pending
        };
        let reference = if row.event == REPO_BATCH_RESULT {
            row.commit().map(|commit| Reference::Commit {
                sha: commit.as_str().to_owned(),
            })
        } else {
            row.card(&p.repo)
                .map(|card| Reference::Card { card: Wide(card) })
        };
        entries.push(NotificationHistoryEntry {
            event: row.event.clone(),
            at_ms: row.at_ms,
            outcome,
            retry_at_ms: row.retry_at_ms.filter(|_| outcome == Outcome::Pending),
            reference,
        });
    }
    let mut view = api::result(&NotificationHistory {
        identity: p.identity,
        repo: p.repo,
        entries,
    })?;
    // Only the payload mutant selects facts from the outbox.
    let entries = view["entries"]
        .as_array_mut()
        .expect("history entries serialize as an array");
    for (entry, row) in entries.iter_mut().zip(rows) {
        if let Some(payload) = row.mutant_payload {
            entry["payload"] = Value::String(payload);
        }
    }
    Ok(view)
}
