//! The card methods (#325) through the API line handler, on the boards of two identities.

mod blocker_chain;
mod export;
mod link;
mod migrate;
mod page;
mod place;
mod summary;

use std::sync::Arc;

use bosun_api::rpc::code;
use bosun_core::{Ctx, Event, Item, ItemId, step};
use bosun_queue::{Card, marker};
use bosun_store::{CardActor, CardColumn, NewItem, Snapshot, Store, Write};
use serde_json::{Value, json};

use crate::agent::Binding;
use crate::board::{blocking, board_of, item_id};
use crate::view_tests::{TOKEN, World, card_of};

const VALID_BODY: &str = "A change.\n\n```bosun\nverdict = 'true'\n```\n";
const WARNING_BODY: &str = "As in #42, keep the card.\n\n```bosun\nverdict = 'true'\n```\n";
const AT: i64 = 1_800_000_000_000;

async fn world() -> World {
    World::with_queue("", true).await
}

fn store(world: &World) -> &Store {
    &world.state.identities["a"].store
}

fn user(mut params: Value) -> Value {
    params["identity"] = json!("a");
    params["operator"] = json!(TOKEN);
    params
}

async fn new_card(world: &World, repo: Option<&str>, text: &str) -> u64 {
    world
        .ok(
            "card.new",
            user(json!({"repo": repo, "title": "A card", "body": text})),
        )
        .await["card"]
        .as_u64()
        .unwrap()
}

async fn show(world: &World, card: u64) -> Value {
    world
        .ok("card.show", json!({"identity": "a", "card": card}))
        .await
}

fn assert_user_history(detail: &Value, kinds: &[&str]) {
    let history = detail["history"].as_array().unwrap();
    assert!(history.iter().all(|event| event["actor"] == "user"));
    assert_eq!(
        history
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        kinds
    );
}

async fn poll_card(world: &World, card: u64) -> Card {
    let board = board_of(&world.state.identities["a"], "alpha").unwrap();
    blocking(move || {
        board
            .poll(None)
            .unwrap()
            .card(bosun_queue::ItemId(card))
            .unwrap()
            .clone()
    })
    .await
}

async fn set_column(world: &World, card: u64, column: CardColumn) {
    store(world)
        .writer()
        .write(vec![Write::CardMoved {
            card,
            column,
            note: None,
            actor: CardActor::Bosun,
            at_ms: AT,
        }])
        .await
        .unwrap();
}

#[tokio::test]
async fn a_card_is_created_edited_moved_and_shown() {
    let world = world().await;
    let first = new_card(&world, Some("alpha"), VALID_BODY).await;
    let new = world
        .ok(
            "card.new",
            user(json!({"repo": "alpha", "title": "Second", "body": "Draft text"})),
        )
        .await;
    let card = new["card"].as_u64().unwrap();
    assert_eq!(new["item"], item_id("alpha", card));
    let row = store(&world).reader().card(card).await.unwrap().unwrap();
    assert_eq!(row.column, CardColumn::Backlog);
    assert_eq!(row.key.len(), 32);
    assert!(row.key.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let body = format!(
        "{}blocked-by = [{first}]\n```\n",
        VALID_BODY.trim_end_matches("```\n")
    );
    let edited = world
        .ok(
            "card.edit",
            user(json!({"card": card, "title": "Updated", "body": body, "labels": ["review"]})),
        )
        .await;
    assert_eq!(edited["edit_pending"], false);
    world
        .ok("card.rank", user(json!({"card": card, "before": first})))
        .await;
    let list = world
        .ok("card.list", json!({"identity": "a", "column": "Backlog"}))
        .await;
    assert_eq!(list[0]["card"], card);
    assert_eq!(list[1]["card"], first);
    assert!(list[0]["rank"].as_i64().unwrap() < list[1]["rank"].as_i64().unwrap());
    world.ok("card.rank", user(json!({"card": card}))).await;
    let list = world.ok("card.list", json!({"identity": "a"})).await;
    assert_eq!(list[1]["card"], card);

    for body in ["First user note.", "Second user note."] {
        world
            .ok("card.comment", user(json!({"card": card, "body": body})))
            .await;
    }
    world
        .ok("card.move", user(json!({"card": card, "column": "Done"})))
        .await;
    let view = world
        .ok("queue.get", json!({"identity": "a", "repo": "alpha"}))
        .await;
    assert_eq!(card_of(&view, "Done", card)["title"], "Updated");

    let detail = show(&world, card).await;
    assert_eq!(detail["repo"], "alpha");
    assert_eq!(detail["body"], body);
    assert_eq!(detail["labels"], json!(["review"]));
    assert_eq!(detail["blocked_by"], json!([first]));
    let journal = detail["journal"].as_array().unwrap();
    assert_eq!(journal.len(), 2);
    assert_eq!(journal[0]["body"], "First user note.");
    assert_eq!(journal[1]["body"], "Second user note.");
    assert!(journal.iter().all(|entry| entry["author"] == "user"));
    assert_user_history(
        &detail,
        &[
            "created",
            "edited",
            "ranked",
            "ranked",
            "commented",
            "commented",
            "moved",
        ],
    );
    let board = board_of(&world.state.identities["a"], "alpha").unwrap();
    blocking(move || board.comment(bosun_queue::ItemId(card), "A report.", "report"))
        .await
        .unwrap();
    let detail = show(&world, card).await;
    assert_eq!(detail["journal"].as_array().unwrap().len(), 2);
    assert_eq!(
        detail["daemon_comments"],
        json!([{"key": "report", "body": "A report."}])
    );
    let row = store(&world).reader().card(card).await.unwrap().unwrap();
    assert_eq!(row.comments[2].body, marker::embed("report", "A report."));
    world.close().await;
}

#[tokio::test]
async fn closing_reopening_archiving_and_restoring_are_recorded() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    for closed in [true, false] {
        world
            .ok("card.close", user(json!({"card": card, "closed": closed})))
            .await;
    }
    world
        .ok(
            "card.archive",
            user(json!({"card": card, "archived": true})),
        )
        .await;
    let archived = world
        .ok(
            "card.list",
            json!({"identity": "a", "archived": true, "repo": "alpha"}),
        )
        .await;
    assert_eq!(archived[0]["card"], card);
    assert_eq!(
        world.ok("card.list", json!({"identity": "a"})).await,
        json!([])
    );
    world
        .ok(
            "card.archive",
            user(json!({"card": card, "archived": false})),
        )
        .await;
    let detail = show(&world, card).await;
    assert!(detail.get("closed_ms").is_none());
    assert!(detail.get("archived_ms").is_none());
    assert_user_history(
        &detail,
        &["created", "closed", "reopened", "archived", "restored"],
    );
    world.close().await;
}

#[tokio::test]
async fn every_write_needs_the_operator_token() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let before = show(&world, card).await;
    for (method, params) in [
        (
            "card.new",
            json!({"repo": "alpha", "title": "Other", "body": VALID_BODY}),
        ),
        ("card.edit", json!({"card": card, "title": "changed"})),
        ("card.move", json!({"card": card, "column": "Ready"})),
        ("card.rank", json!({"card": card})),
        ("card.comment", json!({"card": card, "body": "A comment."})),
        ("card.close", json!({"card": card, "closed": true})),
        ("card.archive", json!({"card": card, "archived": true})),
    ] {
        let mut params = params;
        params["identity"] = json!("a");
        for token in [None, Some("wrong-token")] {
            if let Some(token) = token {
                params["operator"] = json!(token);
            }
            let error = world.call(method, params.clone()).await.unwrap_err();
            assert_eq!(error["code"], code::UNAUTHORIZED, "{method}: {error}");
        }
    }
    assert_eq!(show(&world, card).await, before);
    let list = world.ok("card.list", json!({"identity": "a"})).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    world.close().await;
}

#[tokio::test]
async fn an_agent_credential_cannot_move_a_card_to_ready() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let served = &world.state.identities["a"];
    let repo = served.repos.snapshot().list[0].1.clone();
    let agent = world
        .state
        .credentials
        .issue(Binding {
            identity: "a".to_owned(),
            item: ItemId::new(item_id("alpha", card)),
            attempt: 1,
            session: "test-session".to_owned(),
            repo: repo.path.clone(),
            checkout: repo.path,
            worktree: None,
            commit_env: Arc::default(),
            policy: repo.policy,
            allow_protected: Vec::new(),
            commit_lock: tokio::sync::Mutex::new(()),
            writer: served.store.writer().clone(),
            reader: served.store.reader().clone(),
            on_blocking: Box::new(|| {}),
        })
        .unwrap();
    for (method, mut params) in [
        ("card.move", user(json!({"card": card, "column": "Ready"}))),
        (
            "card.place",
            place::params(&show(&world, card).await, "Ready", json!({"type": "top"})),
        ),
    ] {
        params["credential"] = json!(agent.token());
        let error = world.call(method, params).await.unwrap_err();
        assert_eq!(error["code"], code::UNAUTHORIZED, "{method}: {error}");
    }
    assert_eq!(show(&world, card).await["column"], "Backlog");
    world.close().await;
}

#[tokio::test]
async fn a_card_of_another_identity_is_not_found() {
    let world = world().await;
    let created = world.ok(
        "card.new",
        json!({"identity": "b", "operator": TOKEN, "repo": "beta", "title": "Beta", "body": VALID_BODY}),
    ).await;
    let card = created["card"].as_u64().unwrap();
    for (method, params) in [
        ("card.show", json!({"card": card})),
        ("card.edit", json!({"card": card, "title": "changed"})),
        ("card.move", json!({"card": card, "column": "Ready"})),
        ("card.rank", json!({"card": card})),
        ("card.comment", json!({"card": card, "body": "changed"})),
        ("card.close", json!({"card": card, "closed": true})),
        ("card.archive", json!({"card": card, "archived": true})),
    ] {
        let error = world.call(method, user(params)).await.unwrap_err();
        assert_eq!(error["code"], code::NOT_FOUND, "{method}: {error}");
    }
    let error = world
        .call(
            "card.new",
            user(json!({"repo": "beta", "title": "New", "body": ""})),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::INVALID_PARAMS);
    for params in [
        json!({"identity": "a"}),
        json!({"identity": "a", "repo": "beta"}),
    ] {
        assert_eq!(world.ok("card.list", params).await, json!([]));
    }
    let detail = world
        .ok("card.show", json!({"identity": "b", "card": card}))
        .await;
    assert_eq!(detail["title"], "Beta");
    assert_eq!(detail["history"].as_array().unwrap().len(), 1);
    let my_card = new_card(&world, Some("alpha"), VALID_BODY).await;
    assert_eq!(my_card, card);
    assert_eq!(show(&world, my_card).await["repo"], "alpha");
    world.close().await;
}

#[tokio::test]
async fn a_move_to_ready_runs_the_lint_and_refuses_on_an_error() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), "No contract.").await;
    let move_params = user(json!({"card": card, "column": "Ready"}));
    let error = world
        .call("card.move", move_params.clone())
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::FAILED);
    assert_eq!(error["data"][0]["severity"], "error");
    assert!(
        error["data"][0]["message"]
            .as_str()
            .unwrap()
            .contains("no ```bosun")
    );
    assert_eq!(show(&world, card).await["column"], "Backlog");
    assert_eq!(show(&world, card).await["blocked_by"], json!([]));
    world
        .ok(
            "card.edit",
            user(json!({"card": card, "body": WARNING_BODY})),
        )
        .await;
    let moved = world.ok("card.move", move_params).await;
    assert_eq!(moved["warnings"][0]["severity"], "warning");
    assert!(
        moved["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("#42")
    );
    assert_eq!(show(&world, card).await["column"], "Ready");
    world.close().await;
}

#[tokio::test]
async fn a_new_ready_card_checks_blockers_on_its_board() {
    let world = world().await;
    let blocker = new_card(&world, None, "Inbox.").await;
    let body = format!("```bosun\nverdict = 'true'\nblocked-by = [{blocker}]\n```\n");
    let params =
        user(json!({"repo": "alpha", "title": "Blocked", "body": body, "column": "Ready"}));
    let error = world.call("card.new", params.clone()).await.unwrap_err();
    assert_eq!(error["code"], code::FAILED);
    assert_eq!(error["data"][0]["severity"], "error");
    assert_eq!(
        world
            .ok("card.list", json!({"identity": "a", "repo": "alpha"}))
            .await,
        json!([])
    );
    world
        .ok("card.edit", user(json!({"card": blocker, "repo": "alpha"})))
        .await;
    let created = world.ok("card.new", params).await;
    let card = created["card"].as_u64().unwrap();
    assert_eq!(show(&world, card).await["column"], "Ready");
    assert_eq!(show(&world, card).await["blocked_by"], json!([blocker]));
    world.close().await;
}

#[tokio::test]
async fn the_user_cannot_move_a_card_into_a_daemon_column() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    for column in ["In progress", "Verify", "Needs you"] {
        let error = world
            .call("card.move", user(json!({"card": card, "column": column})))
            .await
            .unwrap_err();
        assert_eq!(error["code"], code::INVALID_PARAMS);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("Backlog, Ready or Done")
        );
        assert_eq!(show(&world, card).await["column"], "Backlog");
    }
    world.close().await;
}

#[tokio::test]
async fn an_inbox_card_needs_a_repository_before_ready() {
    let world = world().await;
    let card = new_card(&world, None, VALID_BODY).await;
    let list = world.ok("card.list", json!({"identity": "a"})).await;
    assert_eq!(list[0]["card"], card);
    assert!(list[0].get("repo").is_none());
    assert!(show(&world, card).await.get("item").is_none());
    for (method, params) in [
        (
            "card.new",
            json!({"title": "Inbox", "body": VALID_BODY, "column": "Ready"}),
        ),
        ("card.move", json!({"card": card, "column": "Ready"})),
    ] {
        let error = world.call(method, user(params)).await.unwrap_err();
        assert_eq!(error["code"], code::FAILED);
        assert_eq!(error["message"], "the card has no repository");
    }
    assert_eq!(show(&world, card).await["column"], "Backlog");
    world.close().await;
}

#[tokio::test]
async fn a_repository_with_a_legacy_queue_can_have_backlog_cards_only() {
    let world = World::with_queue("", false).await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    for (method, params) in [
        (
            "card.new",
            json!({"repo": "alpha", "title": "Ready", "body": VALID_BODY, "column": "Ready"}),
        ),
        ("card.move", json!({"card": card, "column": "Ready"})),
    ] {
        let error = world.call(method, user(params)).await.unwrap_err();
        assert_eq!(error["code"], code::FAILED);
        assert!(error["message"].as_str().unwrap().contains("kind board"));
    }
    assert_eq!(show(&world, card).await["column"], "Backlog");
    world.close().await;
}

#[tokio::test]
async fn an_edit_in_flight_is_pending() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    set_column(&world, card, CardColumn::InProgress).await;
    let snapshot = bosun_queue::Snapshot::take(&poll_card(&world, card).await, |_| false).unwrap();
    let id = ItemId::new(item_id("alpha", card));
    let claimed = step(&Item::new(id.clone()), &Event::Claim, &Ctx::at(AT)).unwrap();
    let running = step(&claimed.item, &Event::ClaimConfirmed, &Ctx::at(AT)).unwrap();
    let repo = world.state.identities["a"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    store(&world)
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: id.clone(),
                name: "alpha".to_owned(),
                repo,
                card_key: Some(card.to_string()),
                at_ms: AT,
            }),
            Write::Transition {
                stepped: claimed,
                at_ms: AT,
            },
            Write::Snapshot(Snapshot {
                item: id,
                key: "test-claim".to_owned(),
                taken_ms: AT,
                hash: snapshot.hash.clone(),
                body: snapshot.body,
                contract_json: "{}".to_owned(),
                comments_json: "[]".to_owned(),
                config_hash: None,
                policy_hash: None,
                base_sha: None,
                branch: None,
                base_refs_json: None,
                base_stash_json: None,
            }),
            Write::Transition {
                stepped: running,
                at_ms: AT + 1,
            },
        ])
        .await
        .unwrap();

    let edited = world
        .ok(
            "card.edit",
            user(json!({"card": card, "body": WARNING_BODY})),
        )
        .await;
    assert_eq!(edited["edit_pending"], true);
    let detail = show(&world, card).await;
    assert_eq!(detail["body"], WARNING_BODY);
    assert_eq!(detail["state"], "running");
    let view = world
        .ok("queue.get", json!({"identity": "a", "repo": "alpha"}))
        .await;
    let queued = card_of(&view, "In progress", card);
    assert_eq!(queued["edit_pending"], true);
    assert_eq!(queued["snapshot_hash"], snapshot.hash);

    let error = world
        .call("card.edit", user(json!({"card": card, "repo": "beta"})))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::INVALID_PARAMS);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("only in Backlog")
    );
    for column in [CardColumn::InProgress, CardColumn::Verify] {
        set_column(&world, card, column).await;
        let error = world
            .call(
                "card.archive",
                user(json!({"card": card, "archived": true})),
            )
            .await
            .unwrap_err();
        assert_eq!(error["code"], code::FAILED);
        assert!(show(&world, card).await.get("archived_ms").is_none());
    }
    world.close().await;
}

#[tokio::test]
async fn closing_a_card_shows_it_closed_to_the_loop() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    set_column(&world, card, CardColumn::InProgress).await;
    assert!(!poll_card(&world, card).await.closed);
    world
        .ok("card.close", user(json!({"card": card, "closed": true})))
        .await;
    assert!(poll_card(&world, card).await.closed);
    world.close().await;
}
