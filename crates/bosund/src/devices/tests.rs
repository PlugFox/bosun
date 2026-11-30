use std::path::Path;

use super::*;

const T: i64 = 1_800_000_000_000;

fn phone() -> Sampler {
    Sampler {
        instance: "phone".to_owned(),
        serial: "FIXTURE0001".to_owned(),
        every: Duration::from_secs(30),
        told: BTreeSet::new(),
        pruned: std::collections::BTreeMap::new(),
    }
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
