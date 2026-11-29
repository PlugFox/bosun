use super::*;
use crate::{Options, Store, Write};

const T: i64 = 1_700_000_000_000;
const HOUR_MS: i64 = 60 * 60 * 1000;

fn window(kind: &str, start_ms: i64, reset_ms: i64) -> LimitWindow {
    LimitWindow {
        provider: "claude".to_owned(),
        kind: kind.to_owned(),
        start_ms,
        reset_ms,
        source: WindowSource::Reported,
    }
}

/// #10: a window is one row per provider, kind and reset that keeps its first sighting
/// (`mutant_store_window_keeps_last_sighting`: the later one) and stays `reported` when seen
/// as `inferred`; the windows read are those that reset after the time asked, in reset order
/// (`mutant_store_windows_unfiltered`: all of them); a kind is stored cut to 64 characters, an
/// empty one as `other`.
#[tokio::test]
async fn a_window_is_stored_once_per_reset_with_its_first_sighting() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let reader = store.reader();
    let writer = store.writer();
    assert_eq!(reader.limit_windows(0).await.unwrap(), []);
    let r = T + 5 * HOUR_MS;
    let r2 = T + 7 * 24 * HOUR_MS;
    for start in [T + 10, T, T + 20] {
        writer
            .write(vec![Write::LimitWindow(window("five_hour", start, r))])
            .await
            .unwrap();
    }
    writer
        .write(vec![Write::LimitWindow(window("seven_day", T, r2))])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r - 1).await.unwrap(),
        [window("five_hour", T, r), window("seven_day", T, r2)]
    );
    assert_eq!(
        reader.limit_windows(r).await.unwrap(),
        [window("seven_day", T, r2)]
    );

    let mut inferred = window("seven_day", T, r2);
    inferred.source = WindowSource::Inferred;
    writer
        .write(vec![Write::LimitWindow(inferred)])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r).await.unwrap(),
        [window("seven_day", T, r2)]
    );

    let r3 = r2 + HOUR_MS;
    writer
        .write(vec![
            Write::LimitWindow(window(&"k".repeat(100), T, r3)),
            Write::LimitWindow(window("", T, r3)),
        ])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r2).await.unwrap(),
        [window(&"k".repeat(64), T, r3), window("other", T, r3)]
    );
}
