//! Progress reads a completed scheduler poll and the current slot arbitration.

use bosun_store::CardActor;
use serde_json::{Value, json};

use super::*;
use crate::web::tests::{read_rpc, with_rpc_server};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ready_wait_reason_keeps_a_later_candidate_after_an_earlier_dependency_block() {
    let mut scene = Scene::on_own_board().await;
    let mut sibling = Scene::on_own_board().await;
    sibling.name = "sibling".to_owned();
    scene.config_more = sibling.repo_config_text("'docs/frozen'");
    std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
    let mut api = scene.open_api().await;
    api.control = scene.control.clone();
    scene.blockers = api.blockers.clone();
    sibling.use_store(&api.identities["test"].store).await;
    let api = Arc::new(api);
    let mut prerequisite = card(1, "Blocker", "false", "Synthetic dependency.");
    prerequisite.column = Column::Backlog;
    let mut earlier = card(2, "Earlier", "false", "Waiting on the dependency.");
    earlier.body = earlier
        .body
        .replace("verdict = ", "blocked-by = [1]\nverdict = ");
    scene.write_board(&[prerequisite, earlier]);
    let eligible = card(3, "Later", "false", "Eligible once a slot becomes free.");
    let (options, deps) = scene.options_and_deps(None, scene.queue());
    let (_config, rx) = watch::channel(Arc::new(scene.config()));
    let mut executor = Loop::new(options, deps, rx);
    let busy = scene.control.slot_join("test", "sibling", 0, 1);
    busy.recovered(1);

    with_rpc_server(&api, scene.config(), async |addr, token| {
        let read = async |repo| {
            let result = read_rpc(
                addr,
                token,
                "status.overview",
                json!({"identity": "test", "progress_repo": repo}),
            )
            .await;
            let progress = &result["result"]["progress"];
            assert_eq!(progress["repo"], repo, "{result}");
            progress["ready_wait"].clone()
        };
        assert_eq!(read("demo").await["reason"], "unavailable");
        executor.schedule().await;
        let only_blocked = read("demo").await;
        assert_eq!(only_blocked["reason"], "dependencies");
        assert_eq!(only_blocked["dependencies"], json!([2]));
        assert!(only_blocked["candidate"].is_null());

        scene.write_board(std::slice::from_ref(&eligible));
        executor.schedule().await;
        let slot = read("demo").await;
        assert_eq!(slot["reason"], "slot", "{slot}");
        assert_eq!(slot["candidate"], 3);
        assert_eq!(slot["dependencies"], json!([2]));
        assert_eq!(read("sibling").await["reason"], "unavailable");

        sibling.write_board(&[card(4, "Sibling", "false", "Independent Ready work.")]);
        drop(busy);
        let next = read("demo").await;
        assert_eq!(next["reason"], "next_tick", "{next}");
        assert_eq!(next["candidate"], 3);
        assert_eq!(next["dependencies"], json!([2]));
        assert!(scene.state(3).await.is_none());

        scene
            .store
            .writer()
            .write(vec![Write::CardEdited {
                card: 3,
                title: None,
                body: Some("Edited since the last scheduler poll.".to_owned()),
                labels: None,
                repo: None,
                actor: CardActor::User,
                at_ms: now_ms(),
            }])
            .await
            .unwrap();
        let stale = read("demo").await;
        assert_eq!(stale["reason"], "stale");
        assert_eq!(stale["candidate"], Value::Null);
    })
    .await;
    drop(executor);
    crate::state::shut_down(Arc::try_unwrap(api).unwrap().identities).await;
}
