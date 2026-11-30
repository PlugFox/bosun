use std::path::Path;

use super::*;

const T: i64 = 1_800_000_000_000;

fn limit(metric: Metric, hold_tenths: i32, hysteresis_tenths: i32) -> Limit {
    Limit {
        metric,
        hold_tenths,
        hysteresis_tenths,
    }
}

fn battery(c: f64) -> Reading {
    Reading::Device(Metrics {
        battery_c: Some(c),
        ..Metrics::default()
    })
}

fn battery_and_zone(battery: f64, zone: f64) -> Reading {
    Reading::Device(Metrics {
        battery_c: Some(battery),
        zone_max_c: Some(zone),
        ..Metrics::default()
    })
}

fn is_hot(heat: &Heat) -> bool {
    matches!(heat, Heat::Hot { .. })
}

/// #11 B: the readings of `fixtures/adb/oscillating-battery.txt` around a `hold` of 42 C with a
/// `hysteresis` of 2 change the hold three times (hot at 42.1, cool at 39.9, hot at 42.1), not
/// at every crossing of 42. `mutant_thermal_no_hysteresis` clears below 42: six changes.
#[test]
fn an_oscillating_reading_changes_the_hold_at_its_thresholds_not_at_every_crossing() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/adb/oscillating-battery.txt");
    let text = std::fs::read_to_string(path).unwrap();
    let limits = [limit(Metric::BatteryC, 420, 20)];
    let mut heat = Heat::Cool;
    let mut states = String::new();
    let mut changes = 0;
    for (n, line) in text.lines().enumerate() {
        let tenths: i32 = line.trim().parse().unwrap();
        let at = T + i64::try_from(n).unwrap() * 30_000;
        let next = observe(&heat, &battery(f64::from(tenths) / 10.0), &limits, at);
        if is_hot(&next) != is_hot(&heat) {
            changes += 1;
        }
        heat = next;
        states.push_str(if is_hot(&heat) { "H" } else { "C" });
    }
    assert_eq!(states, "CHHHHHCHH");
    assert_eq!(changes, 3);
    assert_eq!(
        heat,
        Heat::Hot {
            metric: Metric::BatteryC,
            value_tenths: 421,
            since_ms: T + 7 * 30_000
        }
    );
    assert_eq!(
        detail(&heat, &limits),
        "hot: battery 42.1 C at or above 42.0 C"
    );
}

/// #11 B: a sample that does not give the metric that holds a device keeps it hot, as does a
/// lost reading; a cool device stays cool. `mutant_thermal_unread_clears` counts the
/// unavailable metric as below its clear level, and the device cools.
#[test]
fn an_unavailable_metric_keeps_the_device_as_it_was() {
    let limits = [limit(Metric::BatteryC, 420, 20)];
    let hot = observe(&Heat::Cool, &battery(42.4), &limits, T);
    assert!(is_hot(&hot), "{hot:?}");

    let unread = Reading::Device(Metrics {
        zone_max_c: Some(30.0),
        ..Metrics::default()
    });
    assert_eq!(observe(&hot, &unread, &limits, T + 1), hot);
    let lost = Reading::Lost("error: device 'FIXTURE0001' not found".to_owned());
    assert_eq!(observe(&hot, &lost, &limits, T + 2), hot);
    assert_eq!(observe(&Heat::Cool, &unread, &limits, T + 3), Heat::Cool);
    assert_eq!(observe(&Heat::Cool, &lost, &limits, T + 4), Heat::Cool);
    assert_eq!(observe(&Heat::Cool, &battery(50.0), &[], T + 5), Heat::Cool);
}

/// #11 B: with a battery and a zone limit, the device stays hot while either is at its hold,
/// even when the one that made it hot has cleared, and cools when both are clear.
#[test]
fn the_hottest_limit_holds_until_every_limit_is_clear() {
    let limits = [
        limit(Metric::BatteryC, 420, 20),
        limit(Metric::ZoneC, 450, 20),
    ];
    let hot = observe(&Heat::Cool, &battery_and_zone(43.0, 40.0), &limits, T);
    assert_eq!(
        hot,
        Heat::Hot {
            metric: Metric::BatteryC,
            value_tenths: 430,
            since_ms: T
        }
    );
    let still = observe(&hot, &battery_and_zone(39.0, 46.0), &limits, T + 1);
    assert_eq!(
        still,
        Heat::Hot {
            metric: Metric::ZoneC,
            value_tenths: 460,
            since_ms: T
        }
    );
    assert_eq!(
        detail(&still, &limits),
        "hot: zone max 46.0 C at or above 45.0 C"
    );
    let cool = observe(&still, &battery_and_zone(39.0, 42.0), &limits, T + 2);
    assert_eq!(cool, Heat::Cool);

    let status = [limit(Metric::ThermalStatus, 30, 10)];
    let hot = observe(
        &Heat::Cool,
        &Reading::Device(Metrics {
            thermal_status: Some(4),
            ..Metrics::default()
        }),
        &status,
        T,
    );
    assert_eq!(detail(&hot, &status), "hot: thermal status 4 at or above 3");
}
