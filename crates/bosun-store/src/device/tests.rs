use super::*;
use crate::{Options, Store, Write};

const T: i64 = 1_700_000_000_000;

fn answered(resource: &str, ts_ms: i64) -> DeviceSample {
    DeviceSample {
        resource: resource.to_owned(),
        serial: "FIXTURE0001".to_owned(),
        item_key: "local:1".to_owned(),
        ts_ms,
        took_ms: 180,
        state: DeviceState::Device,
        detail: None,
        thermal_status: Some(1),
        zone_max_c: Some(43.5),
        zones: BTreeMap::from([("cpu-0".to_owned(), 41.0), ("cpu-1".to_owned(), 43.5)]),
        cpu_khz_max: Some(1_804_800),
        mem_total_kb: Some(7_682_344),
        mem_available_kb: Some(3_021_444),
        battery_c: Some(36.1),
        battery_level: Some(82),
    }
}

fn lost(resource: &str, ts_ms: i64) -> DeviceSample {
    DeviceSample {
        resource: resource.to_owned(),
        serial: "FIXTURE0001".to_owned(),
        item_key: "local:1".to_owned(),
        ts_ms,
        took_ms: 40,
        state: DeviceState::Lost,
        detail: Some("error: device 'FIXTURE0001' not found".to_owned()),
        thermal_status: None,
        zone_max_c: None,
        zones: BTreeMap::new(),
        cpu_khz_max: None,
        mem_total_kb: None,
        mem_available_kb: None,
        battery_c: None,
        battery_level: None,
    }
}

/// #11 B: both kinds of sample read back as written, by resource and in time order; the prune
/// deletes the samples older than its bound and nothing else, and again nothing more
/// (`mutant_store_device_samples_kept`: it deletes nothing).
#[tokio::test]
async fn a_device_sample_is_stored_and_pruned_by_its_retention() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let reader = store.reader();
    let writer = store.writer();
    assert_eq!(reader.device_samples("phone", 0).await.unwrap(), []);

    writer
        .write(vec![
            Write::DeviceSample(lost("phone", T + 30_000)),
            Write::DeviceSample(answered("phone", T)),
            Write::DeviceSample(answered("tablet", T + 10_000)),
        ])
        .await
        .unwrap();
    assert_eq!(
        reader.device_samples("phone", 0).await.unwrap(),
        [answered("phone", T), lost("phone", T + 30_000)]
    );
    assert_eq!(
        reader.device_samples("tablet", 0).await.unwrap(),
        [answered("tablet", T + 10_000)]
    );

    for _ in 0..2 {
        writer
            .write(vec![Write::PruneDeviceSamples {
                before_ms: T + 20_000,
            }])
            .await
            .unwrap();
        assert_eq!(
            reader.device_samples("phone", 0).await.unwrap(),
            [lost("phone", T + 30_000)]
        );
        assert_eq!(reader.device_samples("tablet", 0).await.unwrap(), []);
    }
    store.close().await.unwrap();
}
