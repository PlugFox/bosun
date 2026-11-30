//! The heat policy of a sampled device (#11 B, part B's lower threshold): whether a device's
//! readings hold it, so that no new lease is granted on it.
//!
//! - A device is [`Heat::Cool`] or [`Heat::Hot`]. A cool device becomes hot at the first
//!   reading whose limited metric (`[resource.<name>.adb.limit.<metric>]`, in the file's order)
//!   is at or above its `hold`.
//! - A hot device becomes cool only when the metric that holds it is given and is below
//!   `hold - hysteresis`, and no other limited metric is at or above its own `hold`; while
//!   another one is, that one holds it. The hysteresis is what keeps a reading that oscillates
//!   around `hold` from flapping the hold at every crossing.
//! - A metric the sample does not give (unavailable) changes nothing, and neither does a lost
//!   reading: the device stays as it was. A device with no limit is never hot.
//! - Values are compared in tenths of the metric's unit (a degree Celsius, or one level of the
//!   thermal status), each reading rounded to the nearest tenth.
//!
//! This module is pure: the sampler ([`crate::devices`]) runs it on each sample and gives the
//! lease manager the change ([`crate::leases::Leases::set_hot`]). The upper threshold, which
//! would suspend the holder's session, is not built: whether a suspended session survives its
//! network timeouts is open (#11).

use bosun_config::{Limit, Metric};

use crate::adb::{Metrics, Reading};

/// Whether a device's readings hold it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Heat {
    /// No limit holds it.
    #[default]
    Cool,
    /// `metric` reached its `hold`: no new lease is granted on the device.
    Hot {
        /// The metric that holds it.
        metric: Metric,
        /// Its value when it began to hold the device, in tenths.
        value_tenths: i32,
        /// When the device became hot.
        since_ms: i64,
    },
}

/// `metric` of `metrics` in tenths of its unit, rounded to the nearest tenth; `None` when the
/// device does not give it.
pub(crate) fn tenths(metrics: &Metrics, metric: Metric) -> Option<i32> {
    let value = match metric {
        Metric::BatteryC => metrics.battery_c?,
        Metric::ZoneC => metrics.zone_max_c?,
        Metric::ThermalStatus => f64::from(metrics.thermal_status?),
        _ => return None,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a temperature or a level, far inside i32"
    )]
    Some((value * 10.0).round() as i32)
}

/// The heat after `reading`, taken at `now_ms`, of a device that was `heat` with `limits`.
pub(crate) fn observe(heat: &Heat, reading: &Reading, limits: &[Limit], now_ms: i64) -> Heat {
    let Reading::Device(metrics) = reading else {
        return *heat;
    };
    let at_hold = |limit: &Limit| {
        tenths(metrics, limit.metric)
            .filter(|&value| value >= limit.hold_tenths)
            .map(|value| (limit.metric, value))
    };
    match *heat {
        Heat::Cool => limits
            .iter()
            .find_map(at_hold)
            .map_or(Heat::Cool, |(metric, value)| Heat::Hot {
                metric,
                value_tenths: value,
                since_ms: now_ms,
            }),
        Heat::Hot {
            metric, since_ms, ..
        } => {
            let Some(limit) = limits.iter().find(|l| l.metric == metric) else {
                // Its limit is gone from the configuration: the others decide.
                return observe(&Heat::Cool, reading, limits, now_ms);
            };
            let clear = clear_tenths(limit);
            let value = tenths(metrics, metric);
            // Mutant (`mutant_thermal_unread_clears`): an unavailable metric counts as below
            // its clear level.
            let value = if bosun_mutant::mutant!("mutant_thermal_unread_clears") {
                value.or(Some(i32::MIN))
            } else {
                value
            };
            let Some(value) = value else {
                return *heat;
            };
            if value >= clear {
                return *heat;
            }
            // Another limit at its own hold keeps the device hot and holds it now.
            match limits
                .iter()
                .filter(|l| l.metric != metric)
                .find_map(at_hold)
            {
                Some((metric, value)) => Heat::Hot {
                    metric,
                    value_tenths: value,
                    since_ms,
                },
                None => Heat::Cool,
            }
        }
    }
}

/// The level, in tenths, below which `limit` lets a hot device go: `hold - hysteresis`.
pub(crate) fn clear_tenths(limit: &Limit) -> i32 {
    // Mutant (`mutant_thermal_no_hysteresis`): the hold clears below `hold`.
    if bosun_mutant::mutant!("mutant_thermal_no_hysteresis") {
        limit.hold_tenths
    } else {
        limit.hold_tenths - limit.hysteresis_tenths
    }
}

/// `tenths` of `metric` as shown: `42.1 C` for a temperature, `4` for the thermal status.
pub(crate) fn shown(metric: Metric, tenths: i32) -> String {
    let value = f64::from(tenths) / 10.0;
    if metric.is_temperature() {
        format!("{value:.1} C")
    } else if tenths % 10 == 0 {
        format!("{}", tenths / 10)
    } else {
        format!("{value:.1}")
    }
}

/// The metric's name as shown: `battery`, `zone max`, `thermal status`.
pub(crate) fn name(metric: Metric) -> &'static str {
    match metric {
        Metric::BatteryC => "battery",
        Metric::ZoneC => "zone max",
        _ => "thermal status",
    }
}

/// A hot device's gate detail: `hot: battery 42.1 C at or above 42.0 C`; empty for a cool one.
pub(crate) fn detail(heat: &Heat, limits: &[Limit]) -> String {
    let Heat::Hot {
        metric,
        value_tenths,
        ..
    } = *heat
    else {
        return String::new();
    };
    let hold = limits
        .iter()
        .find(|l| l.metric == metric)
        .map_or(value_tenths, |l| l.hold_tenths);
    format!(
        "hot: {} {} at or above {}",
        name(metric),
        shown(metric, value_tenths),
        shown(metric, hold)
    )
}

#[cfg(test)]
mod tests;
