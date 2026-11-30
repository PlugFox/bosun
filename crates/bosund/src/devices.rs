//! The sampler of Android devices (#11 B): each `[resource.<name>.adb]` instance is sampled
//! over adb ([`crate::adb`]) every `every` while an item holds it, or while it is hot.
//!
//! - **Only while an item holds the device.** A period with no item holding the instance runs
//!   no `adb` command at all: nothing on the host, nothing on the device's side. This is how
//!   sampling does not keep a phone awake when no item holds it. A `bosun with` command's
//!   lease does not start sampling. An item lets go of its leases while it is parked (E24), so
//!   a device held by an item is the device in use.
//! - **A device released hot is sampled until it cools.** Each reading runs the heat policy of
//!   the device's `limit` tables ([`crate::thermal`]); a change is given to the lease manager
//!   ([`crate::leases::Leases::set_hot`]: no new lease while it is hot) and logged. While it is
//!   hot it is sampled every period with no holder too, then sampling stops. A sample with no
//!   holder is stored nowhere (no identity owns it): it only sets the reading and the heat. A
//!   device with no `limit` is never hot.
//! - **Each holder's identity gets its own row** (#2): a sample is stored once per holder, in
//!   that holder's identity's store, with its item as `item_key`; an identity's store holds
//!   only its own items' samples. At most once an hour, every period's step prunes each
//!   served identity's samples older than `[retention] device_samples`, whether or not the
//!   device is due and whether or not that identity holds it; a failed prune is logged and
//!   tried again the next period.
//! - **A lost device pauses its holder's repository.** The first answer that is
//!   [`crate::adb::Reading::Lost`] is enough (no confirmation count), so a device unplugged
//!   while held is found by the next sample, within one period. Each holder is told once: its
//!   repository is tripped ([`crate::control::Control::trip`], until `bosun resume`), and its
//!   identity alone gets `device_lost` and `control_changed`. The session in flight is not
//!   killed (a pause lets its attempt finish); the lease is not released (#11: "releases
//!   nothing by itself"); after the lease ends, the watch and quarantine of #206 take over. A
//!   device that comes back does not lift the pause: the operator resumes. Only current
//!   holders are remembered as told, so a later holder of the same device is told again, and
//!   only until the device answers again, so a second loss under the same hold is told too.
//! - **Its own cost** is each sample's `took_ms`, the command's wall time, stored and shown
//!   with the period (`lease.list`'s reading, the TUI's Resources tab): the measure of #11's
//!   "Sampling is cheap and its own cost is measured". Whether it stays under 0.5 % of one
//!   core is checked on a real device.
//! - The last reading of each device is kept by the lease manager
//!   ([`crate::leases::Leases::set_reading`]), in memory: it names no holder.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bosun_api::{DeviceReadingView, EventBody};
use bosun_config::{AdbDevice, Config, Limit};
use bosun_core::ItemId;
use bosun_store::{DeviceSample, DeviceState, Write};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::adb::{Adb, Answer, Metrics, Reading};
use crate::leases::Hot;
use crate::state::State;
use crate::thermal::Heat;

/// The longest one sample's `adb` call may take.
const TIMEOUT_CAP: Duration = Duration::from_secs(10);

/// How often the old samples of an identity are pruned, at most.
const PRUNE_EVERY_MS: i64 = 3_600_000;

/// What one sample makes happen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Effect {
    /// A row of `device_sample` in the store of `identity`.
    Store {
        identity: String,
        sample: DeviceSample,
    },
    /// The device is lost while `item` of `identity` holds it: told once per holder.
    Lost {
        identity: String,
        item: ItemId,
        detail: String,
    },
    /// The device's last reading, for `lease.list`.
    Reading(DeviceReadingView),
    /// The device's heat changed ([`crate::thermal`]): hot with its detail, or cool.
    Heat(Option<Hot>),
}

/// The sampler of one device instance.
#[derive(Debug)]
pub(crate) struct Sampler {
    /// The resource instance.
    pub(crate) instance: String,
    /// Its adb serial.
    pub(crate) serial: String,
    /// The sample period.
    pub(crate) every: Duration,
    /// The holders told of the device's loss; only current holders are kept, and none past
    /// an answer of the device.
    told: BTreeSet<ItemId>,
    /// When each identity's old samples were last pruned.
    pruned: std::collections::BTreeMap<String, i64>,
    /// The device's limits (`[resource.<name>.adb.limit.<metric>]`), in the file's order.
    pub(crate) limits: Vec<Limit>,
    /// Whether its readings hold it ([`crate::thermal`]).
    pub(crate) heat: Heat,
    /// The log line of the last change of `heat`.
    heat_line: String,
}

impl Sampler {
    /// The sampler of `instance`, the device `adb`.
    pub(crate) fn new(instance: &str, adb: &AdbDevice) -> Self {
        Self::with(instance, &adb.serial, adb.every, adb.limits.clone())
    }

    /// The sampler of `instance`, the device `serial` sampled every `every` with `limits`.
    pub(crate) fn with(instance: &str, serial: &str, every: Duration, limits: Vec<Limit>) -> Self {
        Self {
            instance: instance.to_owned(),
            serial: serial.to_owned(),
            every,
            told: BTreeSet::new(),
            pruned: std::collections::BTreeMap::new(),
            limits,
            heat: Heat::Cool,
            heat_line: String::new(),
        }
    }

    /// Whether this period samples: some item holds the device, or it is hot (a device
    /// released hot is sampled until it cools, then no longer).
    pub(crate) fn due(&self, holders: &[(ItemId, String)]) -> bool {
        // Mutant (`mutant_devices_hot_unsampled_after_release`): the heat is ignored.
        let hot = matches!(self.heat, Heat::Hot { .. })
            && !bosun_mutant::mutant!("mutant_devices_hot_unsampled_after_release");
        // Mutant (`mutant_devices_sample_unheld`): the device is sampled with no holder.
        bosun_mutant::mutant!("mutant_devices_sample_unheld") || !holders.is_empty() || hot
    }

    /// The `adb` call's timeout: the shorter of the period and 10 s.
    pub(crate) fn timeout(&self) -> Duration {
        self.every.min(TIMEOUT_CAP)
    }

    /// The effects of `answer`, taken at `now_ms` while `holders` held the device.
    pub(crate) fn observe(
        &mut self,
        holders: &[(ItemId, String)],
        answer: &Answer,
        now_ms: i64,
    ) -> Vec<Effect> {
        self.told
            .retain(|told| holders.iter().any(|(item, _)| item == told));
        let reading = crate::adb::read(answer);
        // Mutant (`mutant_devices_told_kept_on_answer`): an answer keeps the told holders, so a
        // second loss under the same hold is told to no one.
        if matches!(reading, Reading::Device(_))
            && !bosun_mutant::mutant!("mutant_devices_told_kept_on_answer")
        {
            self.told.clear();
        }
        let mut effects = Vec::new();
        for (item, identity) in holders {
            // Mutant (`mutant_devices_other_store`): every row names the first holder's
            // identity.
            let identity = if bosun_mutant::mutant!("mutant_devices_other_store") {
                &holders[0].1
            } else {
                identity
            };
            effects.push(Effect::Store {
                identity: identity.clone(),
                sample: self.sample(item, &reading, answer.took_ms, now_ms),
            });
        }
        if let Reading::Lost(detail) = &reading {
            // Mutant (`mutant_devices_lost_not_tripped`): a lost reading yields no `Lost`.
            if !bosun_mutant::mutant!("mutant_devices_lost_not_tripped") {
                for (item, identity) in holders {
                    if self.told.insert(item.clone()) {
                        effects.push(Effect::Lost {
                            identity: identity.clone(),
                            item: item.clone(),
                            detail: detail.clone(),
                        });
                    }
                }
            }
        }
        effects.push(Effect::Reading(DeviceReadingView {
            at_ms: now_ms,
            state: match reading {
                Reading::Device(_) => "device",
                Reading::Lost(_) => "lost",
            }
            .to_owned(),
            summary: match &reading {
                Reading::Device(metrics) => summary(metrics),
                Reading::Lost(detail) => detail.clone(),
            },
            took_ms: answer.took_ms,
            every_ms: u64::try_from(self.every.as_millis()).unwrap_or(u64::MAX),
        }));
        let heat = crate::thermal::observe(&self.heat, &reading, &self.limits, now_ms);
        if heat != self.heat {
            effects.push(Effect::Heat(self.heat_change(&heat, &reading)));
            self.heat = heat;
        }
        effects
    }

    /// What the lease manager is told when the heat becomes `heat` at `reading`, with its log
    /// line kept in `heat_line`.
    fn heat_change(&mut self, heat: &Heat, reading: &Reading) -> Option<Hot> {
        let instance = &self.instance;
        match *heat {
            Heat::Hot {
                metric, since_ms, ..
            } => {
                let detail = crate::thermal::detail(heat, &self.limits);
                let clear = self
                    .limits
                    .iter()
                    .find(|l| l.metric == metric)
                    .map_or(0, crate::thermal::clear_tenths);
                self.heat_line = format!(
                    "bosund: resource {instance}: {detail}; no new lease until it falls below {}",
                    crate::thermal::shown(metric, clear)
                );
                Some(Hot { detail, since_ms })
            }
            Heat::Cool => {
                let value = match (self.heat, reading) {
                    (Heat::Hot { metric, .. }, Reading::Device(metrics)) => {
                        crate::thermal::tenths(metrics, metric)
                            .map(|t| crate::thermal::shown(metric, t))
                    }
                    _ => None,
                };
                self.heat_line = format!(
                    "bosund: resource {instance}: cooled to {}; leases are granted again",
                    value.unwrap_or_else(|| "below its limits".to_owned())
                );
                None
            }
        }
    }

    /// The row of `reading` for `item`.
    fn sample(&self, item: &ItemId, reading: &Reading, took_ms: u64, now_ms: i64) -> DeviceSample {
        let (state, detail, metrics) = match reading {
            Reading::Device(metrics) => (DeviceState::Device, None, metrics.clone()),
            Reading::Lost(detail) => (DeviceState::Lost, Some(detail.clone()), Metrics::default()),
        };
        DeviceSample {
            resource: self.instance.clone(),
            serial: self.serial.clone(),
            item_key: item.0.clone(),
            ts_ms: now_ms,
            took_ms,
            state,
            detail,
            thermal_status: metrics.thermal_status,
            zone_max_c: metrics.zone_max_c,
            zones: metrics.zones,
            cpu_khz_max: metrics.cpu_khz_max,
            mem_total_kb: metrics.mem_total_kb,
            mem_available_kb: metrics.mem_available_kb,
            battery_c: metrics.battery_c,
            battery_level: metrics.battery_level,
        }
    }
}

/// A device's metrics in one line: `battery 36.1 C 82%, zones max 43.5 C, thermal status 1,
/// cpu 1805 MHz, memory 3021 of 7682 MB available`, each part left out when unavailable.
pub(crate) fn summary(m: &Metrics) -> String {
    let mut parts = Vec::new();
    let battery = match (m.battery_c, m.battery_level) {
        (Some(c), Some(level)) => Some(format!("battery {c:.1} C {level}%")),
        (Some(c), None) => Some(format!("battery {c:.1} C")),
        (None, Some(level)) => Some(format!("battery {level}%")),
        (None, None) => None,
    };
    parts.extend(battery);
    if let Some(c) = m.zone_max_c {
        parts.push(format!("zones max {c:.1} C"));
    }
    if let Some(status) = m.thermal_status {
        parts.push(format!("thermal status {status}"));
    }
    if let Some(khz) = m.cpu_khz_max {
        parts.push(format!("cpu {} MHz", (khz + 500) / 1000));
    }
    let mb = |kb: u64| kb / 1000;
    match (m.mem_available_kb, m.mem_total_kb) {
        (Some(available), Some(total)) => parts.push(format!(
            "memory {} of {} MB available",
            mb(available),
            mb(total)
        )),
        (Some(available), None) => parts.push(format!("memory {} MB available", mb(available))),
        (None, Some(total)) => parts.push(format!("memory {} MB", mb(total))),
        (None, None) => {}
    }
    parts.join(", ")
}

/// One period of `sampler`: the device's item holders, and when it is due, one `adb` call
/// (in `spawn_blocking`) and its effects.
pub(crate) async fn step(
    state: &State,
    sampler: &mut Sampler,
    adb: &Arc<dyn Adb>,
    now_ms: i64,
    retention: Duration,
) {
    // Mutant (`mutant_devices_prune_only_writers`): only an identity that stores a new sample
    // prunes its old ones, so one that no longer holds the device keeps them forever.
    if !bosun_mutant::mutant!("mutant_devices_prune_only_writers") {
        prune(state, sampler, now_ms, retention).await;
    }
    let holders = state.leases.item_holders(&sampler.instance);
    if !sampler.due(&holders) {
        return;
    }
    let call = adb.clone();
    let serial = sampler.serial.clone();
    let timeout = sampler.timeout();
    let answer = match tokio::task::spawn_blocking(move || call.shell(&serial, timeout)).await {
        Ok(answer) => answer,
        Err(e) => {
            crate::log::log!(
                "bosund: resource {}: the adb call failed: {e}",
                sampler.instance
            );
            return;
        }
    };
    for effect in sampler.observe(&holders, &answer, now_ms) {
        match effect {
            Effect::Store { identity, sample } => {
                store(state, sampler, &identity, sample, now_ms, retention).await;
            }
            Effect::Lost {
                identity,
                item,
                detail,
            } => lost(state, sampler, &identity, &item, &detail, now_ms),
            Effect::Reading(view) => state.leases.set_reading(&sampler.instance, view),
            Effect::Heat(hot) => {
                if state.leases.set_hot(&sampler.instance, hot) {
                    crate::log::log!("{}", sampler.heat_line);
                }
            }
        }
    }
}

/// Whether the old samples of `identity` are due for a prune at `now_ms`: at most once an hour.
fn prune_due(sampler: &Sampler, identity: &str, now_ms: i64) -> bool {
    sampler
        .pruned
        .get(identity)
        .is_none_or(|at| now_ms - at >= PRUNE_EVERY_MS)
}

/// The prune of the samples older than `retention` at `now_ms`.
fn prune_write(now_ms: i64, retention: Duration) -> Write {
    let keep = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
    Write::PruneDeviceSamples {
        before_ms: now_ms.saturating_sub(keep),
    }
}

/// Prunes every served identity's samples older than `retention`, each at most once an hour,
/// whether or not it holds the device now; a failed prune is logged and tried again the next
/// period.
async fn prune(state: &State, sampler: &mut Sampler, now_ms: i64, retention: Duration) {
    for (identity, served) in &state.identities {
        if !prune_due(sampler, identity, now_ms) {
            continue;
        }
        let batch = vec![prune_write(now_ms, retention)];
        match served.store.writer().write(batch).await {
            Ok(()) => {
                sampler.pruned.insert(identity.clone(), now_ms);
            }
            Err(e) => crate::log::log!(
                "bosund: resource {}: the old samples of identity {identity} cannot be pruned: \
                 {e}",
                sampler.instance
            ),
        }
    }
}

/// Writes `sample` to the store of `identity`.
async fn store(
    state: &State,
    sampler: &mut Sampler,
    identity: &str,
    sample: DeviceSample,
    now_ms: i64,
    retention: Duration,
) {
    let Some(served) = state.identities.get(identity) else {
        return;
    };
    let mut batch = vec![Write::DeviceSample(sample)];
    // The prune of today's rule rides with a new sample only under the mutant: [`prune`] does
    // it otherwise.
    let prune = bosun_mutant::mutant!("mutant_devices_prune_only_writers")
        && prune_due(sampler, identity, now_ms);
    if prune {
        batch.push(prune_write(now_ms, retention));
    }
    match served.store.writer().write(batch).await {
        Ok(()) => {
            if prune {
                sampler.pruned.insert(identity.to_owned(), now_ms);
            }
        }
        Err(e) => crate::log::log!(
            "bosund: resource {}: a sample of identity {identity} cannot be stored: {e}",
            sampler.instance
        ),
    }
}

/// Pauses the repository of `item`, which holds the lost device, and tells its identity.
fn lost(
    state: &State,
    sampler: &Sampler,
    identity: &str,
    item: &ItemId,
    detail: &str,
    now_ms: i64,
) {
    let repo = item
        .0
        .split_once('#')
        .map_or(item.0.as_str(), |(repo, _)| repo);
    let (instance, serial) = (&sampler.instance, &sampler.serial);
    let reason =
        format!("device {instance} (adb {serial}) was lost while {item} held it: {detail}");
    state.control.trip(identity, repo, reason, now_ms);
    crate::log::log!(
        "bosund: resource {instance}: device {serial} is lost while {item} holds it ({detail}); \
         repository {repo} is paused until bosun resume"
    );
    let Some(served) = state.identities.get(identity) else {
        return;
    };
    served.events.publish(EventBody::DeviceLost {
        repo: repo.to_owned(),
        item: item.to_string(),
        resource: instance.clone(),
        detail: detail.to_owned(),
    });
    served.events.publish(EventBody::ControlChanged {
        state: "paused".to_owned(),
        repo: Some(repo.to_owned()),
    });
}

/// One task per sampled instance ([`crate::leases::Leases::sampled`]): a [`step`] every
/// `every`, with `[retention] device_samples` of the configuration in force.
pub(crate) fn spawn(
    state: &Arc<State>,
    config: &watch::Receiver<Arc<Config>>,
    adb: &Arc<dyn Adb>,
) -> Vec<JoinHandle<()>> {
    state
        .leases
        .sampled()
        .into_iter()
        .map(|(instance, device)| {
            let state = state.clone();
            let config = config.clone();
            let adb = adb.clone();
            tokio::spawn(async move {
                let mut sampler = Sampler::new(&instance, &device);
                let mut ticks = tokio::time::interval(sampler.every);
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    let retention = config.borrow().retention.device_samples;
                    let now = crate::executor::now_ms();
                    step(&state, &mut sampler, &adb, now, retention).await;
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
