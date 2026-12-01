use bosun_core::{Ctx, Event, Exit, Item, ItemId, SpawnMode, step};

use super::*;
use crate::{NewItem, Options, Repo, RunEnd, RunStart, Store, Write};

const ALPHA: &str = "c:\\demo\\alpha";
const BETA: &str = "c:\\demo\\beta";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const T0: i64 = 1_700_000_000_000;

fn repo(path: &str) -> Write {
    Write::Repo(Repo {
        name: None,
        path: path.to_owned(),
        remote: None,
        default_branch: None,
    })
}

async fn open_store(dir: &tempfile::TempDir) -> Store {
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    store
        .writer()
        .write(vec![repo(ALPHA), repo(BETA)])
        .await
        .unwrap();
    store
}

fn evaluated(repo: &str, at_ms: i64, run_ms: Option<i64>, took_ms: i64) -> Write {
    Write::HeatEvaluated {
        repo: repo.to_owned(),
        at_ms,
        run_ms,
        took_ms: Some(took_ms),
    }
}

fn failed(repo: &str, at_ms: i64, error: &str) -> Write {
    Write::HeatEvaluationFailed {
        repo: repo.to_owned(),
        at_ms,
        error: error.to_owned(),
    }
}

/// #248: each repository has one row of its last evaluation; a later evaluation replaces the
/// time and keeps the larger watermark; a failure sets only the try and the error (redacted, at
/// most 500 characters), keeping the last evaluation, the watermark and the time it took; the
/// next success clears the error. Both writes of an unknown repository are refused.
#[tokio::test]
async fn the_last_evaluation_is_stored_per_repository_and_a_failure_keeps_the_watermark() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let reader = store.reader();
    assert_eq!(reader.heat_evaluation(ALPHA).await.unwrap(), None);
    assert_eq!(reader.heat_evaluations().await.unwrap(), []);

    store
        .writer()
        .write(vec![
            evaluated(ALPHA, T0, Some(T0 - 10), 7),
            evaluated(BETA, T0 + 1, None, 3),
        ])
        .await
        .unwrap();
    let alpha = HeatEvaluationRow {
        repo: ALPHA.to_owned(),
        at_ms: Some(T0),
        run_ms: Some(T0 - 10),
        tried_ms: T0,
        took_ms: Some(7),
        error: None,
    };
    let beta = HeatEvaluationRow {
        repo: BETA.to_owned(),
        at_ms: Some(T0 + 1),
        run_ms: None,
        tried_ms: T0 + 1,
        took_ms: Some(3),
        error: None,
    };
    assert_eq!(reader.heat_evaluation(ALPHA).await.unwrap(), Some(alpha));
    assert_eq!(
        reader.heat_evaluations().await.unwrap(),
        [
            reader.heat_evaluation(ALPHA).await.unwrap().unwrap(),
            beta.clone()
        ]
    );

    // An older watermark, or none, keeps the stored one.
    for run_ms in [Some(T0 - 20), None] {
        store
            .writer()
            .write(vec![evaluated(ALPHA, T0 + 5, run_ms, 8)])
            .await
            .unwrap();
        let row = reader.heat_evaluation(ALPHA).await.unwrap().unwrap();
        assert_eq!(
            (row.at_ms, row.run_ms, row.tried_ms),
            (Some(T0 + 5), Some(T0 - 10), T0 + 5)
        );
    }
    store
        .writer()
        .write(vec![evaluated(ALPHA, T0 + 6, Some(T0 + 4), 9)])
        .await
        .unwrap();
    let ok = reader.heat_evaluation(ALPHA).await.unwrap().unwrap();
    assert_eq!((ok.at_ms, ok.run_ms), (Some(T0 + 6), Some(T0 + 4)));

    // A failure: only the try and the error change.
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz0123";
    let long = format!("the store is busy: {secret} {}", "x".repeat(800));
    store
        .writer()
        .write(vec![failed(ALPHA, T0 + 9, &long)])
        .await
        .unwrap();
    let row = reader.heat_evaluation(ALPHA).await.unwrap().unwrap();
    assert_eq!(
        (row.at_ms, row.run_ms, row.took_ms, row.tried_ms),
        (ok.at_ms, ok.run_ms, ok.took_ms, T0 + 9)
    );
    let error = row.error.unwrap();
    assert!(error.starts_with("the store is busy: "), "{error}");
    assert!(!error.contains(secret), "{error}");
    assert_eq!(error.chars().count(), ERROR_CAP, "{error}");
    assert_eq!(reader.heat_evaluation(BETA).await.unwrap(), Some(beta));

    // The next success clears the error.
    store
        .writer()
        .write(vec![evaluated(ALPHA, T0 + 70, Some(T0 + 4), 2)])
        .await
        .unwrap();
    let row = reader.heat_evaluation(ALPHA).await.unwrap().unwrap();
    assert_eq!((row.error, row.tried_ms), (None, T0 + 70));

    for write in [
        evaluated("c:\\demo\\nowhere", T0, None, 1),
        failed("c:\\demo\\nowhere", T0, "x"),
    ] {
        let refused = store.writer().write(vec![write]).await;
        assert!(
            matches!(&refused, Err(Error::Refused(why)) if why.contains("unknown repository")),
            "{refused:?}"
        );
    }
    store.close().await.unwrap();
}

/// #248: a failure before any evaluation stores the try and the error alone: no evaluation,
/// no watermark.
#[tokio::test]
async fn a_failure_before_any_evaluation_stores_the_try_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    store
        .writer()
        .write(vec![failed(BETA, T0, "no git")])
        .await
        .unwrap();
    let row = store.reader().heat_evaluation(BETA).await.unwrap().unwrap();
    assert_eq!(
        (
            row.at_ms,
            row.run_ms,
            row.took_ms,
            row.tried_ms,
            row.error.as_deref()
        ),
        (None, None, None, T0, Some("no git"))
    );
    store.close().await.unwrap();
}

/// #248: the newest finished session of a repository is read from its runs: a session that
/// ended days after its item's last transition is found, though `item_histories` over the days
/// of its end has no item (a session's end writes no transition); a run that did not end, one
/// that ends after `to_ms` and one of another repository are not.
#[tokio::test]
async fn the_newest_finished_session_is_read_from_the_runs() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let item = ItemId::new("alpha#1");
    let go = |item: &Item, event: &Event| step(item, event, &Ctx::at(T0)).unwrap();
    let claimed = go(&Item::new(item.clone()), &Event::Claim);
    let running = go(&claimed.item, &Event::ClaimConfirmed);
    let run = |spawn: u32| {
        Write::Run(RunStart {
            item: item.clone(),
            attempt: 1,
            spawn,
            mode: SpawnMode::Fresh,
            provider: "claude".to_owned(),
            session_key: format!("00000000-0000-4000-8000-24800000000{spawn}"),
            started_ms: T0,
            start_sha: None,
            effort: None,
            preset: None,
        })
    };
    let ended = |spawn: u32, ended_ms: i64| {
        Write::RunEnded(RunEnd {
            item: item.clone(),
            attempt: 1,
            spawn,
            exit: Exit::Crash,
            head_sha: None,
            ended_ms,
            background_out: None,
            reason: None,
            resume_note: None,
        })
    };
    store
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: item.clone(),
                name: "alpha".to_owned(),
                repo: ALPHA.to_owned(),
                card_key: None,
                at_ms: T0,
            }),
            Write::Transition {
                stepped: claimed,
                at_ms: T0,
            },
            Write::Transition {
                stepped: running,
                at_ms: T0 + 1,
            },
            run(1),
            run(2),
            run(3),
            ended(1, T0 + 3 * DAY_MS),
            ended(2, T0 + 5 * DAY_MS),
        ])
        .await
        .unwrap();
    let reader = store.reader();
    assert_eq!(reader.newest_run_end(ALPHA, T0).await.unwrap(), None);
    assert_eq!(
        reader.newest_run_end(ALPHA, T0 + 4 * DAY_MS).await.unwrap(),
        Some(T0 + 3 * DAY_MS)
    );
    let to = T0 + 6 * DAY_MS;
    assert_eq!(
        reader.newest_run_end(ALPHA, to).await.unwrap(),
        Some(T0 + 5 * DAY_MS)
    );
    assert_eq!(reader.newest_run_end(BETA, to).await.unwrap(), None);
    assert_eq!(
        reader
            .newest_run_end("c:\\demo\\nowhere", to)
            .await
            .unwrap(),
        None
    );
    let histories = reader.item_histories(T0 + DAY_MS, to).await.unwrap();
    assert!(histories.is_empty(), "{histories:?}");
    store.close().await.unwrap();
}

/// #248: a merge of two repository rows keeps one last evaluation: the row of the repository
/// that stays wins and the other's is deleted; a row of the merged repository alone moves.
#[tokio::test]
async fn a_merged_repository_keeps_the_last_evaluation_of_the_one_that_stays() {
    for both in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("bosun.db"), Options::default())
            .await
            .unwrap();
        // A named repository at alpha, and an unnamed row at beta: when the named one moves to
        // beta, the unnamed row is merged into it.
        let named = |path: &str| {
            Write::Repo(Repo {
                name: Some("demo".to_owned()),
                path: path.to_owned(),
                remote: None,
                default_branch: None,
            })
        };
        store
            .writer()
            .write(vec![named(ALPHA), repo(BETA)])
            .await
            .unwrap();
        let mut writes = vec![evaluated(BETA, T0 + 5, Some(T0 + 4), 2)];
        if both {
            writes.push(evaluated(ALPHA, T0, Some(T0 - 1), 1));
        }
        store.writer().write(writes).await.unwrap();
        store.writer().write(vec![named(BETA)]).await.unwrap();
        let rows = store.reader().heat_evaluations().await.unwrap();
        let expect = if both {
            (Some(T0), Some(T0 - 1))
        } else {
            (Some(T0 + 5), Some(T0 + 4))
        };
        assert_eq!(rows.len(), 1, "{both}: {rows:?}");
        assert_eq!(rows[0].repo, BETA, "{both}: {rows:?}");
        assert_eq!((rows[0].at_ms, rows[0].run_ms), expect, "{both}: {rows:?}");
        store.close().await.unwrap();
    }
}
