//! The watch of a probed resource instance after an item's lease on it ended (#206): a device
//! that vanished during or right after a run is quarantined until an operator clears it.
//!
//! - [`super::Loop::release_leases`] releases an item's leases with
//!   [`crate::leases::Leases::release_watched`], which marks each probed instance it held
//!   watched (and blocked) under the manager's lock, before any waiter is served; then it
//!   spawns [`watch`] for each, never awaiting it: the loop's `select!` serves the kill switch
//!   and the item in flight, and a watch awaited there would hold both for up to the grace.
//! - The watch probes the instance as the claim does ([`super::health::probe`]), every
//!   `watch_every`, until it passes (the watch ends) or the resource's `quarantine_grace` has
//!   passed since the lease ended (the instance is quarantined with the last probe's detail,
//!   logged, and told once on the item's own store: a `resource_unhealthy` notice with
//!   `quarantine = "set"`). The event name is that of a failing probe, so the channels already
//!   subscribed to it get it.
//! - While the kill switch is thrown the watch ends without quarantining (an operator is at the
//!   console); a kill drops a probe in flight, which kills its child. The watch does not touch
//!   the probe health and holds no lock across an await. A daemon that stops mid-watch
//!   quarantines nothing: the next daemon's claim probe still guards the device.

use std::sync::Arc;
use std::time::Duration;

use bosun_config::{Identity, Repo};
use bosun_core::ItemId;
use bosun_store::Write;
use tokio::sync::watch as signal;

use super::health::{failure_of, probe};
use super::{Shared, now_ms};
use crate::leases::{Probed, Watch};

/// Resolves when the control state changes; never when its sender is gone.
async fn changed(control: &mut signal::Receiver<u64>) {
    if control.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Watches `probed` after `item`'s lease on it ended at `since_ms` (#206): probes it until it
/// passes, or quarantines it once `grace` has passed without a pass.
pub(super) async fn watch(
    shared: Arc<Shared>,
    repo: Repo,
    identity: Identity,
    item: ItemId,
    probed: Probed,
    grace: Duration,
    since_ms: i64,
) {
    let leases = &shared.deps.leases;
    let instance = &probed.instance;
    let name = &shared.options.repo;
    let grace_ms = i64::try_from(grace.as_millis()).unwrap_or(i64::MAX);
    let mut control = shared.deps.control.subscribe();
    // The watch this task ends or quarantines, and no other (a later lease's).
    let watch = Watch {
        item: item.clone(),
        identity: repo.identity.clone(),
        since_ms,
    };
    let stale = || {
        crate::log::log!(
            "bosund: repository {name}: the watch of resource {instance} ends: it is no longer \
             this watch's"
        );
    };
    loop {
        if shared.deps.control.killed() {
            crate::log::log!(
                "bosund: repository {name}: the watch of resource {instance} ends: the kill \
                 switch is thrown"
            );
            if !leases.unwatch(instance, &watch) {
                stale();
            }
            return;
        }
        let result = tokio::select! {
            result = probe(&shared, &repo, &identity, &probed) => result,
            () = changed(&mut control) => continue,
        };
        let detail = match result {
            Ok(()) => {
                crate::log::log!(
                    "bosund: repository {name}: resource {instance} passes its probe after \
                     {item}'s lease ended"
                );
                if !leases.unwatch(instance, &watch) {
                    stale();
                }
                return;
            }
            Err(detail) => detail,
        };
        let now = shared.deps.clock.wall_ms();
        // Mutant (`mutant_leases_quarantine_without_grace`): the first failing probe
        // quarantines.
        if now.saturating_sub(since_ms) < grace_ms
            && !bosun_mutant::mutant!("mutant_leases_quarantine_without_grace")
        {
            tokio::select! {
                () = tokio::time::sleep(shared.options.watch_every) => {}
                () = changed(&mut control) => {}
            }
            continue;
        }
        if !quarantine(&shared, &watch, instance, grace, &detail).await {
            stale();
        }
        return;
    }
}

/// Quarantines `instance`, whose probe did not pass within `grace` after `item`'s lease ended
/// at `since_ms` (`watch`); `detail` is its last failing probe's. Logged, and told once on the
/// item's own store. False (nothing changes) when the instance is no longer watched by `watch`.
async fn quarantine(
    shared: &Arc<Shared>,
    watch: &Watch,
    instance: &str,
    grace: Duration,
    detail: &str,
) -> bool {
    let failure = failure_of(detail);
    let at_ms = shared.deps.clock.wall_ms();
    if !shared
        .deps
        .leases
        .quarantine(instance, watch, at_ms, detail, &failure)
    {
        return false;
    }
    let (item, since_ms) = (&watch.item, watch.since_ms);
    let name = shared.options.repo.clone();
    crate::log::log!(
        "bosund: repository {name}: resource {instance} is quarantined: its probe did not pass \
         within {}s after {item}'s lease ended ({detail}); an operator clears it",
        grace.as_secs()
    );
    let notice = bosun_store::NewNotice {
        key: format!("resource_quarantined:{instance}/{since_ms}"),
        event: "resource_unhealthy".to_owned(),
        repo: name,
        item: Some(item.to_string()),
        facts: std::collections::BTreeMap::from([
            ("resource".to_owned(), instance.to_owned()),
            ("failure".to_owned(), failure),
            ("quarantine".to_owned(), "set".to_owned()),
            ("grace_s".to_owned(), grace.as_secs().to_string()),
        ]),
        at_ms: now_ms(),
    };
    if let Err(e) = shared
        .deps
        .writer
        .write(vec![Write::NoticeQueued(notice)])
        .await
    {
        shared.trouble(format!(
            "the notice of the quarantine of {instance} cannot be queued: {e}"
        ));
    }
    true
}
