//! Import a served board or a TOML file through the card RPC.

use std::path::Path;

use bosun_core::UserCommand;
use bosun_queue::claim::CLAIM_KEY_PREFIX;
use bosun_queue::projects_v2::fake::{FakeGitHub, FakeItem};
use bosun_queue::projects_v2::{Binding as ProjectBinding, ProjectRef};
use bosun_queue::{Column, Comment, LocalFile, ProjectsV2};

use super::{AT, VALID_BODY, World, new_card, show, store, user, world};
use super::{Arc, Card, Ctx, Event, Item, ItemId, NewItem, Value, Write, code, json, step};
use crate::executor::board::{Board, Lazy, Shared, Visibility};

fn card(id: u64, column: Column) -> Card {
    Card {
        id: bosun_queue::ItemId(id),
        title: format!("Card {id}"),
        body: VALID_BODY.to_owned(),
        column,
        labels: Vec::new(),
        draft: false,
        closed: false,
        comments: Vec::new(),
        blocked_by: Vec::new(),
    }
}

fn write_board(path: &Path, cards: &[Card]) {
    std::fs::write(path, LocalFile::render(cards)).unwrap();
}

fn comment(author: &str, key: Option<&str>, body: &str) -> Comment {
    Comment {
        author: author.to_owned(),
        key: key.map(str::to_owned),
        body: body.to_owned(),
    }
}

fn params(file: Option<&Path>, dry_run: bool) -> Value {
    user(json!({"repo": "alpha", "file": file, "dry_run": dry_run}))
}

async fn list(world: &World) -> Value {
    world.ok("card.list", json!({"identity": "a"})).await
}

async fn migrate(world: &World, file: Option<&Path>, dry_run: bool) -> Value {
    world.ok("card.migrate", params(file, dry_run)).await
}

async fn pause(world: &World) {
    world
        .ok("control.pause", user(json!({"repo": "alpha"})))
        .await;
}

async fn existing_item(world: &World, event: &Event) -> ItemId {
    let id = ItemId::new("alpha#3");
    let stepped = step(&Item::new(id.clone()), event, &Ctx::at(AT)).unwrap();
    let repo = world.state.identities["a"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    store(world)
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: id.clone(),
                name: "alpha".to_owned(),
                repo,
                card_key: Some("3".to_owned()),
                at_ms: AT,
            }),
            Write::Transition { stepped, at_ms: AT },
        ])
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn a_local_file_board_is_copied_with_its_numbers_columns_order_and_comments() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    let existing = new_card(&world, Some("alpha"), VALID_BODY).await;
    let mut ready = card(9, Column::Ready);
    ready.labels = vec!["change".to_owned(), "test".to_owned()];
    ready.body =
        "Keep this prose.\n\n```bosun\nverdict = 'false'\nblocked-by = [4]\n```\n".to_owned();
    ready.comments = vec![
        comment("test-user", None, "User text."),
        comment("bosun", Some("report:sticky"), "Last report."),
        comment(
            "bosun",
            Some(&format!("{CLAIM_KEY_PREFIX}old-daemon")),
            "Claimed.",
        ),
    ];
    let mut draft = card(8, Column::Backlog);
    draft.draft = true;
    let mut done = card(4, Column::Done);
    done.closed = true;
    let cards = [
        ready.clone(),
        draft,
        card(3, Column::Ready),
        done,
        card(6, Column::NeedsYou),
    ];
    write_board(&file, &cards);
    let original = std::fs::read(&file).unwrap();

    let report = migrate(&world, Some(&file), false).await;
    let detail = show(&world, 9).await;
    assert_eq!(
        detail["daemon_comments"],
        json!([{"key": "report:sticky", "body": "Last report."}])
    );
    assert_eq!(
        report,
        json!({
            "columns": {"Backlog": 1, "Ready": 2, "Done": 1, "Needs you": 1},
            "skipped": 0,
            "dropped_claim_markers": 1,
            "highest_id": 9,
        })
    );
    let rows = list(&world).await;
    let order = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["card"].as_u64().unwrap(),
                row["column"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            (existing, "Backlog"),
            (8, "Backlog"),
            (9, "Ready"),
            (3, "Ready"),
            (4, "Done"),
            (6, "Needs you")
        ]
    );
    let existing_rank = rows[0]["rank"].as_i64().unwrap();
    assert!(
        rows.as_array().unwrap()[1..]
            .iter()
            .all(|row| row["rank"].as_i64().unwrap() > existing_rank)
    );
    assert_eq!(detail["title"], ready.title);
    assert_eq!(detail["body"], ready.body);
    assert_eq!(detail["labels"], json!(ready.labels));
    assert_eq!(detail["blocked_by"], json!([4]));
    assert_eq!(detail["origin"], "import");
    assert!(
        detail["history"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["actor"] == "import")
    );
    let journal = detail["journal"].as_array().unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["author"], "test-user");
    assert_eq!(journal[0]["body"], "User text.");
    assert!(show(&world, 4).await["closed_ms"].is_i64());
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(new_card(&world, Some("alpha"), VALID_BODY).await, 10);
    world.close().await;
}

#[tokio::test]
async fn a_projects_board_is_copied_and_nothing_is_written_to_it() {
    const REPO: &str = "synthetic-owner/alpha";
    let world = world().await;
    let fake = Arc::new(FakeGitHub::new());
    fake.add_project("synthetic-owner", 1, &Column::ALL.map(Column::name));
    fake.issue(REPO, 12, |issue| {
        issue.title = "Synthetic issue".to_owned();
        issue.body = VALID_BODY.to_owned();
        issue.author = Some("me".to_owned());
    });
    fake.set_items(
        0,
        &[
            FakeItem::Issue(REPO, 12, Some("Ready")),
            FakeItem::Draft("Synthetic draft", "Work in preparation", Some("Backlog")),
        ],
    );
    let connect = fake.clone();
    let queue = Lazy::new(Box::new(move || {
        let binding = ProjectBinding::new(REPO, [ProjectRef::new("synthetic-owner", 1)], ["me"]);
        Ok(Arc::new(ProjectsV2::connect(connect.clone(), binding)?) as Shared)
    }));
    let repos = &world.state.identities["a"].repos;
    let (_, mut alpha) = repos.snapshot().list[0].clone();
    alpha.queue = Some(bosun_config::Queue::Projects {
        owner: "synthetic-owner".to_owned(),
        number: 1,
    });
    repos.insert(
        "alpha",
        alpha,
        Ok(Board {
            queue: Arc::new(queue),
            idle_backoff: true,
            visibility: Arc::new(Visibility::fixed(false)),
        }),
    );
    pause(&world).await;

    let report = migrate(&world, None, false).await;
    assert_eq!(report["columns"], json!({"Ready": 1}));
    assert_eq!(report["highest_id"], 12);
    assert_eq!(report["drafts_left_behind"], 1);
    let detail = show(&world, 12).await;
    assert_eq!(detail["title"], "Synthetic issue");
    assert_eq!(detail["body"], VALID_BODY);
    let requests = fake.requests();
    assert_eq!(fake.count("Items"), 1, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|req| ["Resolve", "Items", "Details"].contains(&req.as_str())),
        "{requests:?}"
    );
    world.close().await;
}

#[tokio::test]
async fn a_migration_is_refused_while_an_item_is_in_flight() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    write_board(&file, &[card(3, Column::Ready)]);
    existing_item(&world, &Event::Claim).await;
    let error = world
        .call("card.migrate", params(Some(&file), false))
        .await
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("drain In progress and Verify first"),
        "{error}"
    );
    assert_eq!(list(&world).await, json!([]));
    world.close().await;
}

#[tokio::test]
async fn a_migration_of_the_served_board_needs_the_pause() {
    let world = World::with_queue("", false).await;
    let repo = world.state.identities["a"].repos.snapshot();
    let Some(bosun_config::Queue::LocalFile { file }) = &repo.list[0].1.queue else {
        panic!("expected a local-file source");
    };
    write_board(file, &[card(3, Column::Ready)]);
    let error = world
        .call("card.migrate", params(None, false))
        .await
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("bosun pause --repo alpha"),
        "{error}"
    );
    assert_eq!(list(&world).await, json!([]));

    pause(&world).await;
    for column in [Column::InProgress, Column::Verify] {
        write_board(file, &[card(3, column)]);
        let error = world
            .call("card.migrate", params(None, false))
            .await
            .unwrap_err();
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("drain In progress and Verify first"),
            "{error}"
        );
        assert_eq!(list(&world).await, json!([]));
    }
    write_board(file, &[card(3, Column::Ready)]);
    assert_eq!(
        migrate(&world, None, false).await["columns"],
        json!({"Ready": 1})
    );
    world.close().await;
}

#[tokio::test]
async fn a_colliding_number_refuses_the_whole_migration() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    assert_eq!(new_card(&world, None, VALID_BODY).await, 1);
    write_board(
        &file,
        &[
            card(2, Column::Backlog),
            card(1, Column::Backlog),
            card(3, Column::Ready),
        ],
    );
    let before = list(&world).await;
    let error = world
        .call("card.migrate", params(Some(&file), false))
        .await
        .unwrap_err();
    assert!(
        error["message"].as_str().unwrap().contains("C-1"),
        "{error}"
    );
    assert_eq!(list(&world).await, before);
    assert_eq!(new_card(&world, None, VALID_BODY).await, 2);
    let before = list(&world).await;
    let error = world
        .call("card.migrate", params(Some(&file), false))
        .await
        .unwrap_err();
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("C-1") && message.contains("C-2"),
        "{error}"
    );
    assert_eq!(list(&world).await, before);
    world.close().await;
}

#[tokio::test]
async fn a_second_run_writes_nothing() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    let mut source = card(3, Column::Done);
    source.closed = true;
    source
        .comments
        .push(comment("test-user", None, "One comment."));
    write_board(&file, &[source]);
    let (first, concurrent) = tokio::join!(
        migrate(&world, Some(&file), false),
        migrate(&world, Some(&file), false)
    );
    assert_eq!(
        first["skipped"].as_u64().unwrap() + concurrent["skipped"].as_u64().unwrap(),
        1
    );
    let detail = show(&world, 3).await;
    assert_eq!(detail["journal"].as_array().unwrap().len(), 1);
    let result = migrate(&world, Some(&file), false).await;
    assert_eq!(result["columns"], json!({}));
    assert_eq!(result["skipped"], 1);
    assert_eq!(result["highest_id"], 3);
    assert_eq!(show(&world, 3).await, detail);
    world.close().await;
}

#[tokio::test]
async fn a_dry_run_writes_nothing_and_answers_the_same_counts() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    write_board(&file, &[card(3, Column::Ready), card(5, Column::Backlog)]);
    let dry_run = migrate(&world, Some(&file), true).await;
    assert_eq!(list(&world).await, json!([]));
    assert_eq!(migrate(&world, Some(&file), false).await, dry_run);
    assert_eq!(dry_run["columns"], json!({"Backlog": 1, "Ready": 1}));
    assert_eq!(dry_run["highest_id"], 5);
    world.close().await;
}

#[tokio::test]
async fn a_migrated_card_keeps_its_items_history() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    write_board(&file, &[card(3, Column::Done)]);
    let id = existing_item(&world, &Event::User(UserCommand::ManualDone)).await;
    let reader = store(&world).reader();
    let before = reader.item(&id).await.unwrap().unwrap();
    migrate(&world, Some(&file), false).await;
    let detail = show(&world, 3).await;
    assert_eq!(detail["state"], "done");
    assert_eq!(detail["item"], "alpha#3");
    let after = reader.item(&id).await.unwrap().unwrap();
    assert_eq!(after.item, before.item);
    assert_eq!(after.updated_ms, before.updated_ms);
    assert_eq!(after.card_key.as_deref(), Some("3"));
    world.close().await;
}

#[tokio::test]
async fn a_file_override_needs_an_absolute_parseable_file_and_an_operator_token() {
    let world = world().await;
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("legacy.toml");
    let error = world
        .call(
            "card.migrate",
            json!({"identity": "a", "repo": "alpha", "file": file}),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::UNAUTHORIZED);
    let error = world
        .call("card.migrate", params(None, false))
        .await
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("already on bosun's board; pass --file"),
        "{error}"
    );
    let error = world
        .call(
            "card.migrate",
            params(Some(Path::new("legacy.toml")), false),
        )
        .await
        .unwrap_err();
    assert!(
        error["message"].as_str().unwrap().contains("absolute path"),
        "{error}"
    );
    std::fs::write(&file, "[[unterminated").unwrap();
    let error = world
        .call("card.migrate", params(Some(&file), false))
        .await
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("the board is not valid"),
        "{error}"
    );
    assert_eq!(list(&world).await, json!([]));
    world.close().await;
}
