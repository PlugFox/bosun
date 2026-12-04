//! Backing up and restoring a board through the card methods.

use bosun_api::{CardBackupFile, CardExport};
use bosun_store::{CardOrigin, NewCard};

use super::*;

async fn export(world: &World, params: Value) -> Vec<CardBackupFile> {
    serde_json::from_value::<CardExport>(world.ok("card.export", params).await)
        .unwrap()
        .files
}

fn restore_params(files: &[CardBackupFile], dry_run: bool) -> Value {
    json!({"identity": "b", "operator": TOKEN, "files": files, "dry_run": dry_run})
}

async fn list(world: &World, identity: &str, archived: bool) -> Value {
    world
        .ok(
            "card.list",
            json!({"identity": identity, "archived": archived}),
        )
        .await
}

#[tokio::test]
async fn export_then_restore_then_export_gives_the_same_files() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("beta", "a")]).await;
    let body = "A change.\r\n\r\n+++\r\n\r\n```bosun\r\nverdict = 'true'\r\n```";
    let journal = "Read the journal.\n+++\n\"Quoted\" \u{7f}";
    let alpha = new_card(&world, Some("alpha"), body).await;
    let beta = new_card(&world, Some("beta"), VALID_BODY).await;
    let inbox = new_card(&world, None, "Inbox draft.").await;
    let dependent_body =
        format!("A dependent card.\n\n```bosun\nverdict = 'true'\nblocked-by = [{alpha}]\n```\n");
    let dependent = new_card(&world, Some("alpha"), &dependent_body).await;
    for (method, params) in [
        (
            "card.edit",
            json!({"card": alpha, "title": "A labelled card", "labels": ["review", "backup"]}),
        ),
        ("card.close", json!({"card": alpha, "closed": true})),
        ("card.archive", json!({"card": beta, "archived": true})),
        ("card.rank", json!({"card": inbox, "before": alpha})),
        ("card.move", json!({"card": alpha, "column": "Done"})),
        (
            "card.comment",
            json!({"card": alpha, "body": "A removed comment."}),
        ),
        ("card.comment", json!({"card": alpha, "body": journal})),
    ] {
        world.ok(method, user(params)).await;
    }
    let board = board_of(&world.state.identities["a"], "alpha").unwrap();
    blocking(move || board.comment(bosun_queue::ItemId(alpha), "A sticky note.", "report"))
        .await
        .unwrap();
    let row = store(&world).reader().card(alpha).await.unwrap().unwrap();
    store(&world)
        .writer()
        .write(vec![Write::CardCommentRemoved {
            card: alpha,
            comment: row.comments[0].id,
            actor: CardActor::User,
            at_ms: crate::executor::now_ms(),
        }])
        .await
        .unwrap();

    let files = export(&world, json!({"identity": "a"})).await;
    assert_eq!(
        files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>(),
        ["C-1.md", "C-2.md", "C-3.md", "C-4.md"]
    );
    let first = &files[0].text;
    assert!(first.ends_with(&format!("+++\n{body}")));
    for text in [
        "Read the journal.",
        "A sticky note.",
        "A removed comment.",
        "removed_ms = ",
    ] {
        assert!(first.contains(text), "missing {text:?} in {first}");
    }
    assert_eq!(
        export(&world, json!({"identity": "a", "repo": "beta"})).await,
        files[1..2]
    );
    assert_eq!(
        export(&world, json!({"identity": "a", "archived": false})).await,
        [files[0].clone(), files[2].clone(), files[3].clone()]
    );
    for dry_run in [true, false] {
        let params = restore_params(&files, dry_run);
        let result = world.ok("card.restore", params).await;
        assert_eq!(result["cards"], 4);
        assert_eq!(result["dry_run"], dry_run);
        assert_eq!(result["unconfigured_repos"], json!(["alpha", "beta"]));
        if dry_run {
            assert_eq!(export(&world, json!({"identity": "b"})).await, []);
        }
    }
    assert_eq!(export(&world, json!({"identity": "b"})).await, files);
    for archived in [false, true] {
        assert_eq!(
            list(&world, "b", archived).await,
            list(&world, "a", archived).await
        );
    }
    let detail = world
        .ok("card.show", json!({"identity": "b", "card": alpha}))
        .await;
    assert_eq!(detail["body"], body);
    assert_eq!(detail["column"], "Done");
    assert!(detail["closed_ms"].is_number());
    assert_eq!(detail["journal"][0]["body"], journal);
    assert_eq!(
        detail["history"].as_array().unwrap().last().unwrap()["kind"],
        "restored"
    );
    let detail = world
        .ok("card.show", json!({"identity": "b", "card": dependent}))
        .await;
    assert_eq!(detail["blocked_by"], json!([alpha]));
    world.close().await;
}

#[tokio::test]
async fn a_card_in_flight_is_restored_in_backlog_with_a_note() {
    let world = world().await;
    let first = new_card(&world, Some("alpha"), VALID_BODY).await;
    let second = new_card(&world, Some("alpha"), VALID_BODY).await;
    set_column(&world, first, CardColumn::InProgress).await;
    set_column(&world, second, CardColumn::Verify).await;
    let files = export(&world, json!({"identity": "a"})).await;
    world
        .ok("card.restore", restore_params(&files, false))
        .await;
    for (card, from) in [(first, "In progress"), (second, "Verify")] {
        let detail = world
            .ok("card.show", json!({"identity": "b", "card": card}))
            .await;
        assert_eq!(detail["column"], "Backlog");
        assert_eq!(detail["journal"][0]["author"], "import");
        assert_eq!(
            detail["journal"][0]["body"],
            format!("Restored to Backlog from {from}.")
        );
        assert!(detail.get("state").is_none());
    }
    world.close().await;
}

#[tokio::test]
async fn a_restore_over_an_existing_card_writes_nothing() {
    let world = world().await;
    for _ in 0..3 {
        new_card(&world, Some("alpha"), VALID_BODY).await;
    }
    let files = export(&world, json!({"identity": "a"})).await;
    world.state.identities["b"]
        .store
        .writer()
        .write(vec![Write::CardCreated(NewCard {
            key: "taken".into(),
            id: Some(2),
            repo: "beta".into(),
            title: "Taken".into(),
            body: "Destination body.".into(),
            column: CardColumn::Backlog,
            labels: vec![],
            origin: CardOrigin::User,
            origin_key: None,
            actor: CardActor::User,
            at_ms: AT,
        })])
        .await
        .unwrap();
    let before = export(&world, json!({"identity": "b"})).await;
    for dry_run in [true, false] {
        let error = world
            .call("card.restore", restore_params(&files, dry_run))
            .await
            .unwrap_err();
        assert!(
            error["message"].as_str().unwrap().contains("C-2.md"),
            "{error}"
        );
        assert_eq!(export(&world, json!({"identity": "b"})).await, before);
    }
    world.close().await;
}

#[tokio::test]
async fn a_broken_file_refuses_the_restore_by_name() {
    let world = world().await;
    for _ in 0..4 {
        new_card(&world, None, "Draft").await;
    }
    let mut files = export(&world, json!({"identity": "a"})).await;
    files[0].text = files[0].text.replace("format = 1", "format = 2");
    files[1].text = files[1].text.replace("id = 2\n", "");
    files[2].text = files[2].text.replace("id = 3", "id = \"unterminated");
    let error = world
        .call("card.restore", restore_params(&files, false))
        .await
        .unwrap_err();
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("C-1.md: unknown format 2"), "{error}");
    assert!(message.contains("C-2.md: missing id"), "{error}");
    assert!(message.contains("C-3.md:"), "{error}");
    assert_eq!(export(&world, json!({"identity": "b"})).await, []);
    world.close().await;
}

#[tokio::test]
async fn an_export_holds_only_its_identitys_cards() {
    let world = world().await;
    new_card(&world, Some("alpha"), "The first board.").await;
    world
        .ok(
            "card.new",
            json!({
                "identity": "b", "operator": TOKEN, "repo": "beta",
                "title": "A different card", "body": "The second board."
            }),
        )
        .await;
    for (identity, body) in [("a", "The first board."), ("b", "The second board.")] {
        let files = export(&world, json!({"identity": identity})).await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "C-1.md");
        assert!(files[0].text.ends_with(body));
    }
    world.close().await;
}

#[tokio::test]
async fn the_next_card_after_a_restore_is_above_the_highest_restored_id() {
    let world = world().await;
    new_card(&world, None, "Draft").await;
    let mut files = export(&world, json!({"identity": "a"})).await;
    files[0].name = "C-50.md".into();
    files[0].text = files[0]
        .text
        .replace("id = 1\n", "id = 50\n")
        .replace("rank = 1", "rank = 12");
    let mut denied = restore_params(&files, false);
    denied.as_object_mut().unwrap().remove("operator");
    assert_eq!(
        world.call("card.restore", denied).await.unwrap_err()["code"],
        code::UNAUTHORIZED
    );
    world
        .ok("card.restore", restore_params(&files, false))
        .await;
    assert_eq!(list(&world, "b", false).await[0]["rank"], 1);
    let created = world
        .ok(
            "card.new",
            json!({
                "identity": "b", "operator": TOKEN, "title": "New card", "body": "Another draft."
            }),
        )
        .await;
    assert_eq!(created["card"], 51);
    world.close().await;
}
