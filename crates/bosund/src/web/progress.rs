//! Extra observations for one repository on the dashboard's `status.overview` read.

use bosun_api::method;
use bosun_api::rpc::{ErrorObject, code};
use bosun_core::ItemId;
use serde_json::{Value, json};

use crate::{api, state::State};

pub(super) async fn overview(state: &State, mut params: Value) -> Result<Value, ErrorObject> {
    let wanted = match params
        .as_object_mut()
        .and_then(|object| object.remove("progress_repo"))
    {
        None | Some(Value::Null) => None,
        Some(Value::String(repo)) => Some(repo),
        _ => {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "Invalid progress repository",
            ));
        }
    };
    let p = api::params::<method::StatusOverview>(params)?;
    let served = state.identity(&p.identity)?;
    let overview = crate::overview::overview(state, served).await?;
    let mut result = api::result(&overview)?;
    if let Some(repo) = wanted
        .as_deref()
        .and_then(|name| overview.repos.iter().find(|repo| repo.repo == name))
    {
        let model = match &repo.current {
            Some(current) if current.attempt > 0 => served
                .store
                .reader()
                .observed_run_model(&ItemId::new(&current.item), current.attempt)
                .await
                .map_err(api::failed)?
                .filter(|model| !model.is_empty() && model.len() <= 256),
            _ => None,
        };
        let next_ready = if repo.slot.as_deref() == Some("waiting")
            && repo.current.is_none()
            && repo.hold.is_none()
            && repo.tripped.is_none()
        {
            state.control.slots().waiting_card(&p.identity, &repo.repo)
        } else {
            None
        };
        result["progress"] = json!({"repo": repo.repo, "model": model, "next_ready": next_ready});
    }
    Ok(result)
}
