//! The executor loop on cards and journal comments in the identity's store (#300).

use bosun_core::publish::report_key;
use bosun_queue::OPERATOR_AUTHOR;
use bosun_store::{CardActor, CardColumn, CardEventKind, Write};
use serde_json::{Value, json};

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_on_the_own_board_runs_to_done() {
    let scene = Scene::on_own_board().await;
    let release = scene.path("verdict-release");
    let verdict = format!(
        "test -f one.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&release)
    );
    scene.write_board(&[card(1, "One", &verdict, "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);

    // Let the Verify projection reach the board while the verdict is in flight.
    wait_for(
        "the verdict to start",
        Duration::from_secs(120),
        async || scene.state(1).await == Some(State::Verifying),
    )
    .await;
    drained(&scene).await;
    std::fs::write(&release, "").unwrap();
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.spawner.spawns.load(Ordering::SeqCst), 1);
    assert!(scene.repo.join("one.txt").exists(), "the change landed");
    assert!(!scene.board.exists());

    let reader = scene.store.reader();
    let row = reader.card(1).await.unwrap().unwrap();
    assert_eq!(row.column, CardColumn::Done);
    let report = report_key(&ItemId::new("demo#1"));
    assert!(
        row.comments.iter().any(|c| {
            c.author == "bosun" && c.key.as_deref() == Some(report.as_str()) && !c.body.is_empty()
        }),
        "{:?}",
        row.comments
    );
    let columns: Vec<_> = reader
        .card_events(1)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            let field = match e.kind {
                CardEventKind::Created => "column",
                CardEventKind::Moved => "to",
                _ => return None,
            };
            let detail: Value = serde_json::from_str(&e.detail_json).unwrap();
            Some((e.actor, detail[field].as_str().unwrap().to_owned()))
        })
        .collect();
    assert_eq!(
        columns,
        [
            (CardActor::User, "ready"),
            (CardActor::Bosun, "in_progress"),
            (CardActor::Bosun, "verify"),
            (CardActor::Bosun, "done"),
        ]
        .map(|(actor, column)| (actor, column.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_moved_back_to_backlog_is_cancelled() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    let started = scene.path("session-started");
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", scene.path("never").display()),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&started).await;
    drained(&scene).await;
    assert_eq!(scene.cards()[0].column, Column::InProgress);
    user_moves(&scene, CardColumn::Backlog).await;

    wait_for(
        "the item and its session to end",
        Duration::from_secs(30),
        async || {
            scene.state(1).await == Some(State::Cancelled)
                && scene.runs(1).await.iter().all(|r| r.ended_ms.is_some())
        },
    )
    .await;
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.cards()[0].column, Column::Backlog);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_card_waits_for_its_blocker_on_the_own_board() {
    let scene = Scene::on_own_board().await;
    let mut one = card(1, "One", "test -f one.txt", "Item one.");
    one.column = Column::Backlog;
    let mut two = card(2, "Two", "test -f two.txt", "Item two.");
    two.body = two
        .body
        .replace("verdict = ", "blocked-by = [\"C-1\"]\nverdict = ");
    scene.write_board(&[two, one]);
    let reader = scene.store.reader();
    let one = reader.card(1).await.unwrap().unwrap();
    let two = reader.card(2).await.unwrap().unwrap();
    assert!(two.rank < one.rank, "ranks follow the order of insertion");
    let column_of_two = || {
        scene
            .cards()
            .into_iter()
            .find(|c| c.id.0 == 2)
            .unwrap()
            .column
    };
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    let (task, watcher) = scene.start(None);

    wait_for(
        "the blocker to be published",
        Duration::from_secs(30),
        async || {
            scene.blockers.of("demo").iter().any(|waiting| {
                waiting.item == ItemId::new("demo#2") && waiting.open == [ItemId::new("demo#1")]
            })
        },
    )
    .await;
    assert_eq!(column_of_two(), Column::Ready);
    let runs = scene.runs(2).await;
    assert!(runs.is_empty(), "{runs:?}");
    user_moves(&scene, CardColumn::Ready).await;

    assert_eq!(
        ended(&scene, 2, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.state(1).await, Some(State::Done(Outcome::Pass)));
    assert_eq!(column_of_two(), Column::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_users_journal_comment_is_in_the_snapshot_and_a_strangers_is_not() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    let at_ms = scene.clock.wall_ms();
    scene
        .store
        .writer()
        .write(
            [
                ("user", "Keep the public API."),
                ("someone", "Change that API."),
            ]
            .into_iter()
            .map(|(author, body)| Write::CardCommented {
                card: 1,
                author: author.to_owned(),
                key: None,
                body: body.to_owned(),
                upsert: false,
                actor: CardActor::User,
                at_ms,
            })
            .collect(),
        )
        .await
        .unwrap();
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();

    let snapshot = scene
        .store
        .reader()
        .snapshot(&ItemId::new("demo#1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&snapshot.comments_json).unwrap(),
        json!([{"author": OPERATOR_AUTHOR, "key": null, "body": "Keep the public API."}])
    );
}

async fn user_moves(scene: &Scene, column: CardColumn) {
    scene
        .store
        .writer()
        .write(vec![Write::CardMoved {
            card: 1,
            column,
            note: None,
            actor: CardActor::User,
            at_ms: scene.clock.wall_ms(),
        }])
        .await
        .unwrap();
}
