use std::path::Path;

use super::*;

const T: i64 = 1_800_000_000_000;

fn phone() -> Sampler {
    Sampler::with("phone", "FIXTURE0001", Duration::from_secs(30), Vec::new())
}

/// An answer of `fixtures/adb/sample.txt` with the battery at `tenths` tenths of a degree.
fn battery_at(tenths: u32) -> Answer {
    let mut answer = answered();
    answer.stdout = answer
        .stdout
        .replace("temperature: 361", &format!("temperature: {tenths}"));
    assert!(answer.stdout.contains(&format!("temperature: {tenths}")));
    answer
}

fn heat(effects: &[Effect]) -> Vec<Option<Hot>> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Heat(hot) => Some(hot.clone()),
            _ => None,
        })
        .collect()
}

/// #11 B: a device that is hot when its holder lets go is still sampled with no holder; a cool
/// sample then yields `Heat(None)` and stores no row, and the device is no longer sampled.
/// `mutant_devices_hot_unsampled_after_release` stops sampling at the release.
#[test]
fn a_device_released_hot_is_sampled_until_it_cools() {
    let limits = vec![bosun_config::Limit {
        metric: bosun_config::Metric::BatteryC,
        hold_tenths: 420,
        hysteresis_tenths: 20,
    }];
    let mut sampler = Sampler::with("phone", "FIXTURE0001", Duration::from_secs(30), limits);
    let held = [holder("alpha#1", "a")];
    let effects = sampler.observe(&held, &battery_at(421), T);
    assert_eq!(
        heat(&effects),
        [Some(Hot {
            detail: "hot: battery 42.1 C at or above 42.0 C".to_owned(),
            since_ms: T
        })]
    );
    assert!(sampler.due(&held));
    assert!(sampler.due(&[]), "a device released hot is not sampled");

    let effects = sampler.observe(&[], &battery_at(410), T + 30_000);
    assert_eq!(heat(&effects), [], "cooled before its clear level");
    assert!(sampler.due(&[]));

    let effects = sampler.observe(&[], &battery_at(399), T + 60_000);
    assert_eq!(heat(&effects), [None]);
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Store { .. })),
        "{effects:?}"
    );
    assert!(matches!(effects.first(), Some(Effect::Reading(_))));
    assert!(!sampler.due(&[]));
}

fn holder(item: &str, identity: &str) -> (ItemId, String) {
    (ItemId::new(item), identity.to_owned())
}

/// The full answer of `fixtures/adb/sample.txt`.
fn answered() -> Answer {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/adb/sample.txt");
    Answer {
        status: Some(0),
        stdout: std::fs::read_to_string(path).unwrap(),
        stderr: String::new(),
        took_ms: 120,
    }
}

/// What adb answers for a device that is no longer attached.
fn unplugged() -> Answer {
    Answer {
        status: Some(1),
        stdout: String::new(),
        stderr: "error: device 'FIXTURE0001' not found\n".to_owned(),
        took_ms: 15,
    }
}

fn lost(effects: &[Effect]) -> Vec<(String, String)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Lost { identity, item, .. } => Some((identity.clone(), item.0.clone())),
            _ => None,
        })
        .collect()
}

/// #11 B: a period with no item holding the device samples nothing (no `adb` command, so an
/// unheld phone is not woken); one with a holder does. `mutant_devices_sample_unheld` samples
/// it unheld.
#[test]
fn a_device_no_item_holds_is_not_sampled() {
    let sampler = phone();
    assert!(!sampler.due(&[]));
    assert!(sampler.due(&[holder("alpha#1", "a")]));
}

/// #2, #11 B: each holder of a capacity-2 device gets the sample in its own identity's store,
/// with its own item. `mutant_devices_other_store` names the first holder's identity on both.
#[test]
fn each_holder_gets_the_sample_in_its_own_identitys_store() {
    let mut sampler = phone();
    let holders = [holder("alpha#1", "a"), holder("beta#2", "b")];
    let effects = sampler.observe(&holders, &answered(), T);
    let stored: Vec<(String, String, DeviceState, u64)> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Store { identity, sample } => Some((
                identity.clone(),
                sample.item_key.clone(),
                sample.state,
                sample.took_ms,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        stored,
        [
            (
                "a".to_owned(),
                "alpha#1".to_owned(),
                DeviceState::Device,
                120
            ),
            (
                "b".to_owned(),
                "beta#2".to_owned(),
                DeviceState::Device,
                120
            ),
        ]
    );
    assert!(lost(&effects).is_empty(), "{effects:?}");
    let Some(Effect::Reading(view)) = effects.last() else {
        panic!("no reading: {effects:?}");
    };
    assert_eq!(view.state, "device");
    assert_eq!(
        view.summary,
        "battery 36.1 C 82%, zones max 43.5 C, thermal status 1, cpu 1805 MHz, memory 3021 of \
         7682 MB available"
    );
    assert_eq!((view.took_ms, view.every_ms), (120, 30_000));
}

/// #11 B: a device that answers at `T` and is unplugged before `T + every` is lost at that
/// sample, the first lost answer being enough; its holder is told once, and a later holder of
/// the same device is told again. `mutant_devices_lost_not_tripped` tells no one.
#[test]
fn an_unplugged_device_is_lost_at_the_next_sample_and_told_once() {
    let mut sampler = phone();
    let first = [holder("alpha#1", "a")];
    assert_eq!(lost(&sampler.observe(&first, &answered(), T)), []);

    let next = T + 30_000;
    let effects = sampler.observe(&first, &unplugged(), next);
    assert_eq!(lost(&effects), [("a".to_owned(), "alpha#1".to_owned())]);
    let Some(Effect::Lost { detail, .. }) =
        effects.iter().find(|e| matches!(e, Effect::Lost { .. }))
    else {
        unreachable!()
    };
    assert_eq!(detail, "error: device 'FIXTURE0001' not found");
    let Some(Effect::Store { sample, .. }) = effects.first() else {
        panic!("no row: {effects:?}");
    };
    assert_eq!(sample.state, DeviceState::Lost);
    assert_eq!(sample.ts_ms, next);
    let Some(Effect::Reading(view)) = effects.last() else {
        panic!("no reading: {effects:?}");
    };
    assert_eq!(view.state, "lost");

    let again = sampler.observe(&first, &unplugged(), next + 30_000);
    assert!(lost(&again).is_empty(), "told twice: {again:?}");

    let later = [holder("alpha#4", "a")];
    let effects = sampler.observe(&later, &unplugged(), next + 60_000);
    assert_eq!(lost(&effects), [("a".to_owned(), "alpha#4".to_owned())]);
}

/// #11 B: a device lost, replugged (it answers again) and lost again while one item still
/// holds it is told both times; two lost answers in a row are told once.
/// `mutant_devices_told_kept_on_answer` keeps the told holder past the answer, so the second
/// loss is told to no one.
#[test]
fn a_device_lost_again_under_the_same_hold_is_told_again() {
    let mut sampler = phone();
    let holders = [holder("demo#1", "a")];
    let demo = [("a".to_owned(), "demo#1".to_owned())];
    assert_eq!(lost(&sampler.observe(&holders, &unplugged(), T)), demo);
    assert_eq!(
        lost(&sampler.observe(&holders, &unplugged(), T + 30_000)),
        []
    );
    assert_eq!(
        lost(&sampler.observe(&holders, &answered(), T + 60_000)),
        []
    );
    assert_eq!(
        lost(&sampler.observe(&holders, &unplugged(), T + 90_000)),
        demo
    );
    assert_eq!(
        lost(&sampler.observe(&holders, &unplugged(), T + 120_000)),
        []
    );
}

/// #11 B: identity `b` held the phone and stored a sample at `T`; then only `a` holds it. A
/// step past the retention and the prune period prunes `b`'s old sample though `b` stores
/// nothing new. `mutant_devices_prune_only_writers` prunes only with a new sample of the
/// identity, so `b`'s row stays.
#[tokio::test]
async fn every_identitys_old_samples_are_pruned_also_when_it_no_longer_holds_the_device() {
    use crate::leases::{Holder, Request};

    let world = crate::view_tests::World::with_resources(crate::view_tests::PHONE).await;
    let state = &world.state;
    let take = |item: &str, repo: &str, identity: &str| {
        state.leases.acquire(Request {
            holder: Holder::Item(ItemId::new(item)),
            names: vec!["phone".to_owned()],
            repo: repo.to_owned(),
            identity: identity.to_owned(),
            writer: None,
        })
    };
    let wait = Duration::from_secs(5);
    tokio::time::timeout(wait, take("beta#1", "beta", "b"))
        .await
        .expect("phone is free")
        .unwrap();
    let (instance, device) = state.leases.sampled().remove(0);
    let mut sampler = Sampler::new(&instance, &device);
    let fake = Arc::new(crate::adb::FakeAdb::default());
    let adb: Arc<dyn Adb> = fake.clone();
    let retention = Duration::from_hours(24);
    // Nothing queued: the fake answers as a device that is not attached.
    step(state, &mut sampler, &adb, T, retention).await;
    let rows_of = |identity: &str| {
        let reader = state.identities[identity].store.reader().clone();
        async move { reader.device_samples("phone", 0).await.unwrap() }
    };
    assert_eq!(rows_of("b").await.len(), 1, "b's sample at T");

    state
        .leases
        .release(&Holder::Item(ItemId::new("beta#1")))
        .await;
    tokio::time::timeout(wait, take("alpha#1", "alpha", "a"))
        .await
        .expect("phone is free")
        .unwrap();
    let keep = i64::try_from(retention.as_millis()).unwrap();
    let now = T + keep + PRUNE_EVERY_MS;
    step(state, &mut sampler, &adb, now, retention).await;
    assert_eq!(fake.calls().len(), 2);
    let kept: Vec<i64> = rows_of("b").await.iter().map(|s| s.ts_ms).collect();
    assert!(
        kept.iter().all(|ts| *ts >= now - keep),
        "b's samples older than the retention are kept: {kept:?}"
    );
    assert!(kept.is_empty(), "{kept:?}");
    let mine: Vec<i64> = rows_of("a").await.iter().map(|s| s.ts_ms).collect();
    assert_eq!(mine, [now]);
    world.close().await;
}
