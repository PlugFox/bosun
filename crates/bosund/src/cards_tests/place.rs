//! Operator placement through the local protocol and the board read by the scheduler.

use super::*;

pub(super) fn params(view: &Value, column: &str, target: Value) -> Value {
    let mut request = user(json!({
        "card": view["card"], "source": view["column"], "source_guard": view["placement_guard"],
        "column": column,
    }));
    request["target"] = target;
    request
}

fn anchor(view: &Value, position: &str) -> Value {
    json!({"type": position, "anchor": view["card"], "guard": view["placement_guard"]})
}

async fn preview(world: &World, view: &Value, target: Value) -> Value {
    world
        .ok(
            "card.ready_preview",
            json!({
                "identity": "a", "card": view["card"], "source": view["column"],
                "source_guard": view["placement_guard"], "target": target,
            }),
        )
        .await
}

#[tokio::test]
async fn ready_admission_preview_rejects_stale_card_anchor_and_settings() {
    let world = world().await;
    let blocker = new_card(&world, Some("alpha"), VALID_BODY).await;
    let target_card = new_card(&world, Some("alpha"), VALID_BODY).await;
    world
        .ok(
            "card.move",
            user(json!({"card": target_card, "column": "Ready"})),
        )
        .await;
    let body =
        format!("Review as in #42.\n\n```bosun\nverdict = 'true'\nblocked-by = [{blocker}]\n```\n");
    let card = new_card(&world, Some("alpha"), &body).await;
    let original = show(&world, card).await;
    let target = anchor(&show(&world, target_card).await, "before");
    let observed = preview(&world, &original, target.clone()).await;
    assert!(observed["preset"].is_null());
    assert!(observed["effort"].is_null());
    assert!(observed["wall_seconds"].is_null());
    assert!(observed["token_eqv"].is_null());
    assert_eq!(observed["findings"][0]["severity"], "warning");
    assert_eq!(observed["unresolved_dependencies"], json!([blocker]));

    world
        .ok("card.edit", user(json!({"card": card, "title": "Updated"})))
        .await;
    let edited = show(&world, card).await;
    let mut request = params(&original, "Ready", target.clone());
    request["ready_preview_guard"] = observed["guard"].clone();
    assert_eq!(
        world.call("card.place", request).await.unwrap_err()["code"],
        code::CONFLICT
    );
    let fresh = preview(&world, &edited, target.clone()).await;
    let mut request = params(&edited, "Ready", target);
    request["ready_preview_guard"] = fresh["guard"].clone();
    world
        .ok(
            "card.edit",
            user(json!({"card": target_card, "title": "Updated anchor"})),
        )
        .await;
    assert_eq!(
        world.call("card.place", request).await.unwrap_err()["code"],
        code::CONFLICT
    );

    let target = anchor(&show(&world, target_card).await, "before");
    let fresh = preview(&world, &edited, target.clone()).await;
    let mut request = params(&edited, "Ready", target.clone());
    request["ready_preview_guard"] = fresh["guard"].clone();
    let mut config = world.config();
    config.budget.item_eqv = Some(500_000);
    world.reload(config).await;
    let error = world.call("card.place", request.clone()).await.unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    assert!(error["message"].as_str().unwrap().contains("preview"));
    assert_eq!(show(&world, card).await, edited);
    assert_eq!(ready_order(&world).await, [target_card]);

    let latest = preview(&world, &edited, target).await;
    assert_eq!(latest["token_eqv"], "500000");
    request["ready_preview_guard"] = latest["guard"].clone();
    world.ok("card.place", request).await;
    assert_eq!(ready_order(&world).await, [card, target_card]);
    world.close().await;
}

async fn ready_order(world: &World) -> Vec<u64> {
    let board = board_of(&world.state.identities["a"], "alpha").unwrap();
    blocking(move || {
        board
            .poll(None)
            .unwrap()
            .cards
            .into_iter()
            .filter(|card| card.column == bosun_queue::Column::Ready && !card.closed)
            .map(|card| card.id.0)
            .collect()
    })
    .await
}

#[tokio::test]
async fn board_place_commits_ready_order_and_history_together() {
    let world = world().await;
    let first = new_card(&world, Some("alpha"), VALID_BODY).await;
    let second = new_card(&world, Some("alpha"), VALID_BODY).await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    for ready in [first, second] {
        world
            .ok("card.move", user(json!({"card": ready, "column": "Ready"})))
            .await;
    }
    let before = show(&world, card).await;
    let stale_anchor = anchor(&show(&world, first).await, "before");
    // The anchor returned to its original column and kept its numeric ID.
    for column in ["Backlog", "Ready"] {
        world
            .ok("card.move", user(json!({"card": first, "column": column})))
            .await;
    }
    assert_eq!(ready_order(&world).await, [first, second]);
    let error = world
        .call("card.place", params(&before, "Ready", stale_anchor))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    assert_eq!(ready_order(&world).await, [first, second]);
    assert_eq!(show(&world, card).await, before);

    let live_anchor = anchor(&show(&world, first).await, "before");
    let placed = world
        .ok("card.place", params(&before, "Ready", live_anchor))
        .await;
    assert_eq!(placed["card"], card);
    assert_eq!(ready_order(&world).await, [card, first, second]);
    let after = show(&world, card).await;
    assert_eq!(after["column"], "Ready");
    assert_user_history(&after, &["created", "moved", "ranked"]);
    let detail: Value =
        serde_json::from_str(after["history"][2]["detail_json"].as_str().unwrap()).unwrap();
    assert_eq!(detail["before"], first);

    world
        .ok(
            "card.place",
            params(
                &after,
                "Ready",
                anchor(&show(&world, second).await, "after"),
            ),
        )
        .await;
    assert_eq!(ready_order(&world).await, [first, second, card]);
    world.close().await;
}

#[tokio::test]
async fn board_place_refuses_a_stale_card_even_in_the_same_column() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let observed = show(&world, card).await;
    world
        .ok("card.edit", user(json!({"card": card, "title": "Revised"})))
        .await;
    let edited = show(&world, card).await;
    let target = json!({"type": "top"});
    let stale = world
        .call("card.place", params(&observed, "Ready", target.clone()))
        .await
        .unwrap_err();
    assert_eq!(stale["code"], code::CONFLICT);
    assert!(stale["message"].as_str().unwrap().contains("Refresh"));
    assert_eq!(show(&world, card).await, edited);
    assert_eq!(ready_order(&world).await, Vec::<u64>::new());
    world
        .ok("card.place", params(&edited, "Ready", target))
        .await;
    assert_eq!(ready_order(&world).await, [card]);
    world.close().await;
}

#[tokio::test]
async fn board_place_runs_ready_lint_and_checks_blockers() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), "No contract.").await;
    let target = json!({"type": "bottom"});
    let before = show(&world, card).await;
    let error = world
        .call("card.place", params(&before, "Ready", target.clone()))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::FAILED);
    assert_eq!(error["data"][0]["severity"], "error");
    assert_eq!(show(&world, card).await, before);

    let blocker = new_card(&world, None, VALID_BODY).await;
    let body = format!("Change.\n\n```bosun\nverdict = 'true'\nblocked-by = [{blocker}]\n```\n");
    world
        .ok("card.edit", user(json!({"card": card, "body": body})))
        .await;
    let before = show(&world, card).await;
    let error = world
        .call("card.place", params(&before, "Ready", target.clone()))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::FAILED);
    assert_eq!(show(&world, card).await, before);
    assert_eq!(ready_order(&world).await, Vec::<u64>::new());

    world
        .ok("card.edit", user(json!({"card": blocker, "repo": "alpha"})))
        .await;
    world
        .ok("card.place", params(&before, "Ready", target))
        .await;
    assert_eq!(ready_order(&world).await, [card]);
    assert_eq!(show(&world, card).await["blocked_by"], json!([blocker]));
    world.close().await;
}

async fn record(world: &World, card: u64, event: Event) {
    let item = ItemId::new(item_id("alpha", card));
    let stepped = step(&Item::new(item.clone()), &event, &Ctx::at(AT)).unwrap();
    let repo = world.state.identities["a"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    store(world)
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item,
                name: "alpha".to_owned(),
                repo,
                card_key: Some(card.to_string()),
                at_ms: AT,
            }),
            Write::Transition { stepped, at_ms: AT },
        ])
        .await
        .unwrap();
}

#[tokio::test]
async fn board_place_refuses_ineligible_sources_and_destinations() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let inbox = new_card(&world, None, VALID_BODY).await;
    let top = json!({"type": "top"});
    let error = world
        .call(
            "card.place",
            params(&show(&world, inbox).await, "Ready", top.clone()),
        )
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    assert!(error["message"].as_str().unwrap().contains("repository"));

    for (method, field) in [("card.close", "closed"), ("card.archive", "archived")] {
        let mut request = user(json!({"card": card}));
        request[field] = json!(true);
        world.ok(method, request.clone()).await;
        let detail = show(&world, card).await;
        let error = world
            .call("card.place", params(&detail, "Backlog", top.clone()))
            .await
            .unwrap_err();
        assert_eq!(error["code"], code::CONFLICT);
        assert_eq!(show(&world, card).await, detail);
        request[field] = json!(false);
        world.ok(method, request).await;
    }
    for (column, name) in [
        (CardColumn::InProgress, "In progress"),
        (CardColumn::Verify, "Verify"),
        (CardColumn::Done, "Done"),
    ] {
        set_column(&world, card, column).await;
        let detail = show(&world, card).await;
        for request in [
            params(&detail, "Backlog", top.clone()),
            params(&show(&world, inbox).await, name, top.clone()),
        ] {
            let error = world.call("card.place", request).await.unwrap_err();
            assert_eq!(error["code"], code::INVALID_PARAMS);
        }
        assert_eq!(show(&world, card).await, detail);
    }

    set_column(&world, card, CardColumn::Ready).await;
    let observed = show(&world, card).await;
    record(&world, card, Event::Claim).await;
    let error = world
        .call("card.place", params(&observed, "Backlog", top))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    let claimed = show(&world, card).await;
    assert_eq!(claimed["state"], "claimed");
    assert_eq!(claimed["column"], "Ready");
    assert_eq!(claimed["history"], observed["history"]);
    world.close().await;
}

#[tokio::test]
async fn board_place_moves_attention_once_the_projection_is_settled() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let inbox = new_card(&world, None, VALID_BODY).await;
    record(&world, card, Event::LintFailed).await;
    set_column(&world, card, CardColumn::NeedsYou).await;
    let detail = show(&world, card).await;
    let target = anchor(&show(&world, inbox).await, "after");
    let request = params(&detail, "Backlog", target);
    let error = world.call("card.place", request.clone()).await.unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    assert_eq!(show(&world, card).await, detail);
    let writes = store(&world)
        .reader()
        .outbox(i64::MAX)
        .await
        .unwrap()
        .into_iter()
        .map(|row| Write::Acknowledge {
            id: row.id,
            revision: row.revision,
            at_ms: AT,
        })
        .collect();
    store(&world).writer().write(writes).await.unwrap();

    world.ok("card.place", request).await;
    let list = world
        .ok("card.list", json!({"identity": "a", "column": "Backlog"}))
        .await;
    assert_eq!(list[0]["card"], inbox);
    assert_eq!(list[1]["card"], card);
    let top = json!({"type": "top"});
    world
        .ok(
            "card.place",
            params(&show(&world, card).await, "Backlog", top.clone()),
        )
        .await;
    let list = world
        .ok("card.list", json!({"identity": "a", "column": "Backlog"}))
        .await;
    assert_eq!(list[0]["card"], card);
    assert_eq!(list[1]["card"], inbox);

    set_column(&world, card, CardColumn::NeedsYou).await;
    world
        .ok(
            "card.place",
            params(&show(&world, card).await, "Ready", top.clone()),
        )
        .await;
    assert_eq!(ready_order(&world).await, [card]);
    world
        .ok(
            "card.place",
            params(&show(&world, card).await, "Backlog", top),
        )
        .await;
    assert_eq!(ready_order(&world).await, Vec::<u64>::new());
    world.close().await;
}

#[tokio::test]
async fn board_place_requires_operator_and_identity_bound_observations() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let other = world.ok(
        "card.new",
        json!({"identity": "b", "operator": TOKEN, "repo": "beta", "title": "Other", "body": VALID_BODY}),
    ).await;
    assert_eq!(other["card"], card);
    let view = show(&world, card).await;
    let mut request = params(&view, "Ready", json!({"type": "bottom"}));
    request["operator"] = json!("foreign-token");
    let error = world.call("card.place", request.clone()).await.unwrap_err();
    assert_eq!(error["code"], code::UNAUTHORIZED);
    request["operator"] = json!(TOKEN);
    request["identity"] = json!("b");
    let error = world.call("card.place", request).await.unwrap_err();
    assert_eq!(error["code"], code::CONFLICT);
    assert_eq!(show(&world, card).await, view);
    let other_view = world
        .ok("card.show", json!({"identity": "b", "card": card}))
        .await;
    assert_user_history(&other_view, &["created"]);
    assert_eq!(other_view["column"], "Backlog");
    world.close().await;
}
