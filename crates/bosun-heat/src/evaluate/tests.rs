//! `evaluate` over a store built here: its freshness and its watermark.

use bosun_core::{Ctx, Event, Exit, Item, ItemId, SpawnMode, step};
use bosun_store::{NewItem, Options, Repo, RunEnd, RunStart, Store, Write};

use super::{SETTLE_MS, evaluate};

const REPO: &str = "c:\\demo\\alpha";
/// 2000-03-01T00:00:00Z.
const T0: i64 = 951_868_800_000;

/// #263: a session counts for freshness only `SETTLE_MS` after it ended. After a stored
/// evaluation, a session ended at `t`: the evaluation at `t + SETTLE_MS - 1` is not fresh and
/// keeps the stored watermark; the one at `t + SETTLE_MS` is fresh and stores `t`
/// (`mutant_heat_fresh_unsettled`).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_session_inside_the_settle_margin_is_not_fresh_yet() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let item = ItemId::new("alpha#1");
    let go = |item: &Item, event: &Event| step(item, event, &Ctx::at(T0)).unwrap();
    let claimed = go(&Item::new(item.clone()), &Event::Claim);
    let running = go(&claimed.item, &Event::ClaimConfirmed);
    let stored_run_ms = T0 - 60_000;
    let run = |spawn: u32, ended_ms: i64| {
        [
            Write::Run(RunStart {
                item: item.clone(),
                attempt: 1,
                spawn,
                mode: SpawnMode::Fresh,
                provider: "claude".to_owned(),
                session_key: format!("00000000-0000-4000-8000-26300000000{spawn}"),
                started_ms: ended_ms - 1000,
                start_sha: None,
                effort: None,
                preset: None,
            }),
            Write::RunEnded(RunEnd {
                item: item.clone(),
                attempt: 1,
                spawn,
                exit: Exit::Ok,
                head_sha: None,
                ended_ms,
                background_out: None,
                reason: None,
                resume_note: None,
            }),
        ]
    };
    store
        .writer()
        .write(vec![
            Write::Repo(Repo {
                name: None,
                path: REPO.to_owned(),
                remote: None,
                default_branch: None,
            }),
            Write::Item(NewItem {
                item: item.clone(),
                name: "alpha".to_owned(),
                repo: REPO.to_owned(),
                card_key: None,
                at_ms: T0 - 120_000,
            }),
            Write::Transition {
                stepped: claimed,
                at_ms: T0 - 120_000,
            },
            Write::Transition {
                stepped: running,
                at_ms: T0 - 119_000,
            },
        ])
        .await
        .unwrap();
    // The stored evaluation, its watermark the session before.
    let mut stored = Vec::from(run(1, stored_run_ms));
    stored.push(Write::HeatEvaluated {
        repo: REPO.to_owned(),
        at_ms: T0,
        run_ms: Some(stored_run_ms),
        took_ms: Some(1),
    });
    store.writer().write(stored).await.unwrap();

    let ended = T0 + 60_000;
    store
        .writer()
        .write(Vec::from(run(2, ended)))
        .await
        .unwrap();

    let reader = store.reader();
    let settling = evaluate(reader, REPO, None, None, ended + SETTLE_MS - 1)
        .await
        .unwrap();
    assert!(!settling.fresh, "{settling:?}");
    assert_eq!(settling.run_ms, Some(stored_run_ms), "{settling:?}");
    store.writer().write(settling.writes).await.unwrap();
    let row = reader.heat_evaluation(REPO).await.unwrap().unwrap();
    assert_eq!(row.run_ms, Some(stored_run_ms), "{row:?}");
    let settled = evaluate(reader, REPO, None, None, ended + SETTLE_MS)
        .await
        .unwrap();
    assert!(settled.fresh, "{settled:?}");
    assert_eq!(settled.run_ms, Some(ended), "{settled:?}");
    assert!(
        settled.writes.iter().any(|write| matches!(
            write,
            Write::HeatEvaluated { run_ms: Some(run_ms), .. } if *run_ms == ended
        )),
        "{:?}",
        settled.writes
    );
    store.writer().write(settled.writes).await.unwrap();
    let row = reader.heat_evaluation(REPO).await.unwrap().unwrap();
    assert_eq!(row.run_ms, Some(ended), "{row:?}");
    store.close().await.unwrap();
}
