//! Read-only outbound routing for a hypothetical event on one served repository.

use bosun_api::notify::{EVENTS, REPO_BATCH_RESULT};
use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    NotificationRoute, NotificationRouteState as RouteState, NotificationRoutingPreview, method,
};
use serde_json::Value;

use crate::{api, executor, state::State};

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
    let admitted = served.repos.snapshot();
    let repo = active
        .repos
        .get(&p.repo)
        .filter(|repo| {
            repo.identity == served.name
                && admitted.list.iter().any(|(name, bound)| {
                    name == &p.repo && bound.identity == repo.identity && bound.key == repo.key
                })
        })
        .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, "repository is unavailable"))?;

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
