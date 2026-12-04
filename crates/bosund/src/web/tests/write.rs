//! The browser's session exchange and operator actions against synthetic cards.

use super::*;
use bosun_store::{CardActor, CardColumn, Write};

pub(super) fn browser_headers(addr: SocketAddr, token: &str) -> String {
    format!("{}Origin: http://{addr}\r\n", auth(addr, token))
}

pub(super) async fn sign_in(addr: SocketAddr, token: &str) -> String {
    let reply = post(addr, "/session", &browser_headers(addr, token), "{}").await;
    status(&reply, 204);
    let cookie = reply
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .expect("the session exchange sets a cookie");
    assert!(cookie.contains("; HttpOnly; SameSite=Strict"));
    assert!(cookie.contains("; Max-Age=1800;"));
    assert!(cookie.contains("; Path=/rpc;"));
    assert!(!cookie.contains(token) && !cookie.contains(TOKEN));
    cookie.split_once(';').unwrap().0.to_owned()
}

pub(super) async fn browser_rpc(
    addr: SocketAddr,
    headers: &str,
    name: &str,
    params: Value,
) -> Value {
    rpc_response(&post(addr, "/rpc", headers, &call(name, params)).await)
}

async fn assert_empty_board(addr: SocketAddr, token: &str) {
    let list = browser_rpc(
        addr,
        &auth(addr, token),
        "card.list",
        json!({"identity": "a"}),
    )
    .await;
    assert_eq!(list["result"], json!([]));
}

#[tokio::test]
async fn web_http_write_requires_cookie_and_bearer() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = browser_headers(addr, token);
        let body = call(
            "card.new",
            json!({"identity": "a", "title": "Draft", "body": ""}),
        );
        let forged = format!("{}=invalid", cookie.split_once('=').unwrap().0);
        for headers in [
            headers.clone(),
            format!("{headers}Cookie: {forged}\r\n"),
            format!("{headers}Cookie: {cookie}; {forged}\r\n"),
            format!("Host: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\n"),
            format!("{}Cookie: {cookie}\r\n", browser_headers(addr, "incorrect")),
        ] {
            status(&post(addr, "/rpc", &headers, &body).await, 401);
        }
        assert_empty_board(addr, token).await;
    })
    .await;
}

#[tokio::test]
async fn browser_create_retries_return_the_same_card() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let request = json!({
            "identity": "a", "title": "Synthetic draft", "body": "",
            "request_key": "0123456789abcdef0123456789abcdef",
        });
        let (first, retry) = tokio::join!(
            browser_rpc(addr, &headers, "card.new", request.clone()),
            browser_rpc(addr, &headers, "card.new", request),
        );
        let card = first["result"]["card"].as_u64().unwrap();
        assert_eq!(retry["result"]["card"], card);
        let rows = rank_board(addr, &headers, "a").await;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["card"], card);
    })
    .await;
}

#[tokio::test]
async fn web_http_write_requires_same_origin() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", auth(addr, token));
        let body = call(
            "card.new",
            json!({"identity": "a", "title": "Draft", "body": ""}),
        );
        let missing = post(addr, "/rpc", &headers, &body).await;
        let foreign = post(
            addr,
            "/rpc",
            &format!("{headers}Origin: https://example.invalid\r\n"),
            &body,
        )
        .await;
        status(&missing, 403);
        status(&foreign, 403);
        let duplicate = format!("{headers}Origin: http://{addr}\r\nOrigin: http://{addr}\r\n");
        status(&post(addr, "/rpc", &duplicate, &body).await, 403);
        assert_empty_board(addr, token).await;
    })
    .await;
}

#[tokio::test]
async fn web_http_write_rejects_non_operator_board_columns() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let result = browser_rpc(
            addr,
            &headers,
            "card.new",
            json!({
                "identity": "a", "repo": "alpha", "title": "Draft", "body": "", "column": "Ready",
            }),
        )
        .await;
        let card = result["result"]["card"].as_u64().unwrap();
        for column in ["Done", "In progress", "Verify", "Needs you", "ready"] {
            let response = browser_rpc(
                addr,
                &headers,
                "card.move",
                json!({
                    "identity": "a", "card": card, "column": column,
                }),
            )
            .await;
            assert_eq!(response["error"]["code"], code::INVALID_PARAMS, "{column}");
        }
        let denied = browser_rpc(
            addr,
            &headers,
            "card.comment",
            json!({
                "identity": "a", "card": card, "operator": TOKEN, "body": "Generic write",
            }),
        )
        .await;
        assert_eq!(denied["error"]["code"], code::METHOD_NOT_FOUND);
        let show = browser_rpc(
            addr,
            &auth(addr, token),
            "card.show",
            json!({"identity": "a", "card": card}),
        )
        .await;
        assert_eq!(show["result"]["column"], "Backlog");
        assert_eq!(show["result"]["journal"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn web_http_write_session_exchange_requires_browser_headers_and_json() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let headers = browser_headers(addr, token);
        for (request_headers, code) in [
            (auth(addr, token), 403),
            (format!("{}Origin: https://example.invalid\r\n", auth(addr, token)), 403),
            (browser_headers(addr, TOKEN), 401),
            (format!("Host: localhost:{}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {token}\r\n", addr.port()), 403),
        ] {
            let response = post(addr, "/session", &request_headers, "{}").await;
            status(&response, code);
            assert!(!response.contains("set-cookie:"));
        }
        let bad = post(addr, "/session", &headers, "[]").await;
        status(&bad, 400);
        assert!(!bad.contains("set-cookie:"));
        let plain = exchange(addr, format!(
            "POST /session HTTP/1.1\r\n{headers}Content-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
        )).await;
        status(&plain, 415);
        assert!(!plain.contains("set-cookie:"));

        let cookie = sign_in(addr, token).await;
        let body = call("card.new", json!({"identity": "a", "title": "Draft", "body": ""}));
        let plain = exchange(addr, format!(
            "POST /rpc HTTP/1.1\r\n{headers}Cookie: {cookie}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )).await;
        status(&plain, 415);
        assert_empty_board(addr, token).await;
    }).await;
}

#[tokio::test]
async fn web_http_write_persists_edits_and_reports_ready_lint() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let created = browser_rpc(
            addr,
            &headers,
            "card.new",
            json!({
                "identity": "a", "repo": "alpha", "title": "Draft", "body": "A draft.",
            }),
        )
        .await;
        let card = created["result"]["card"].as_u64().unwrap();
        let show_params = json!({"identity": "a", "card": card});
        let list_params = json!({"identity": "a", "repo": "alpha"});

        let ready = json!({"identity": "a", "card": card, "column": "Ready"});
        let refused = browser_rpc(addr, &headers, "card.move", ready.clone()).await;
        assert_eq!(refused["error"]["code"], code::FAILED);
        assert_eq!(refused["error"]["data"][0]["severity"], "error");
        assert!(
            refused["error"]["data"][0]["message"]
                .as_str()
                .unwrap()
                .contains("no ```bosun")
        );
        let read_headers = auth(addr, token);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params.clone()).await;
        assert_eq!(list["result"][0]["column"], "Backlog");

        let body = "A change.\n\n```bosun\nverdict = 'true'\n```\n";
        let edited = browser_rpc(
            addr,
            &headers,
            "card.edit",
            json!({
                "identity": "a", "card": card, "title": "Edited draft", "body": body,
            }),
        )
        .await;
        assert_eq!(edited["result"]["card"], card);
        let shown = browser_rpc(addr, &read_headers, "card.show", show_params).await;
        assert_eq!(shown["result"]["title"], "Edited draft");
        assert_eq!(shown["result"]["body"], body);

        let moved = browser_rpc(addr, &headers, "card.move", ready).await;
        assert_eq!(moved["result"]["card"], card);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params.clone()).await;
        assert_eq!(list["result"][0]["column"], "Ready");

        let moved = browser_rpc(
            addr,
            &headers,
            "card.move",
            json!({
                "identity": "a", "card": card, "column": "Backlog",
            }),
        )
        .await;
        assert_eq!(moved["result"]["card"], card);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params).await;
        assert_eq!(list["result"][0]["column"], "Backlog");
    })
    .await;
}

async fn rank_fixture(world: &World, identity: &str, repo: &str) -> u64 {
    world
        .ok(
            "card.new",
            json!({
                "identity": identity, "repo": repo, "operator": TOKEN, "title": "Synthetic card",
                "body": "An ordering fixture.\n\n```bosun\nverdict = 'true'\n```\n",
            }),
        )
        .await["card"]
        .as_u64()
        .unwrap()
}

fn rank_params(card: u64, anchor: u64, column: &str, position: &str) -> Value {
    json!({
        "identity": "a", "card": card,
        "guard": {"anchor": anchor, "column": column, "position": position},
    })
}

async fn rank_board(addr: SocketAddr, headers: &str, identity: &str) -> Value {
    browser_rpc(addr, headers, "card.list", json!({"identity": identity})).await["result"].clone()
}

#[tokio::test]
async fn web_rank_requires_same_current_column() {
    let world = World::with_queue("", true).await;
    let source = rank_fixture(&world, "a", "alpha").await;
    let anchor = rank_fixture(&world, "a", "alpha").await;
    let archived = rank_fixture(&world, "a", "alpha").await;
    world
        .ok(
            "card.archive",
            json!({"identity": "a", "operator": TOKEN, "card": archived, "archived": true}),
        )
        .await;
    let mut foreign = rank_fixture(&world, "b", "beta").await;
    for _ in 0..3 {
        foreign = rank_fixture(&world, "b", "beta").await;
    }
    assert!(foreign > archived);

    with_server(world, async |addr, token| {
        let browser = browser_headers(addr, token);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{browser}Cookie: {cookie}\r\n");
        let initial = rank_board(addr, &headers, "a").await;
        assert_eq!(initial[1]["card"], anchor);
        assert_eq!(initial[1]["column"], "Backlog");
        let stale = rank_params(source, anchor, "Backlog", "after");
        let moved = browser_rpc(
            addr,
            &headers,
            "card.move",
            json!({"identity": "a", "card": anchor, "column": "Ready"}),
        )
        .await;
        assert_eq!(moved["result"]["card"], anchor);

        let expected = rank_board(addr, &headers, "a").await;
        let foreign_board = rank_board(addr, &headers, "b").await;
        for params in [
            stale,
            rank_params(anchor, source, "Backlog", "before"),
            rank_params(source, archived, "Backlog", "before"),
            rank_params(source, foreign, "Backlog", "before"),
            rank_params(source, u64::MAX, "Backlog", "before"),
            rank_params(foreign, source, "Backlog", "before"),
        ] {
            let result = browser_rpc(addr, &headers, "card.rank", params.clone()).await;
            assert_eq!(
                result["error"]["code"],
                code::CONFLICT,
                "{params}: {result}"
            );
        }
        assert_eq!(rank_board(addr, &headers, "a").await, expected);
        assert_eq!(rank_board(addr, &headers, "b").await, foreign_board);

        // A stale Backlog view must also fail when both cards are now in Ready.
        let moved = browser_rpc(
            addr,
            &headers,
            "card.move",
            json!({"identity": "a", "card": source, "column": "Ready"}),
        )
        .await;
        assert_eq!(moved["result"]["card"], source);
        let expected = rank_board(addr, &headers, "a").await;
        let result = browser_rpc(
            addr,
            &headers,
            "card.rank",
            rank_params(anchor, source, "Backlog", "before"),
        )
        .await;
        assert_eq!(result["error"]["code"], code::CONFLICT);
        assert_eq!(rank_board(addr, &headers, "a").await, expected);
    })
    .await;
}

#[tokio::test]
async fn web_rank_reorders_only_the_authenticated_live_column() {
    let world = World::with_queue("", true).await;
    let first = rank_fixture(&world, "a", "alpha").await;
    let first_ready = rank_fixture(&world, "a", "alpha").await;
    let second = rank_fixture(&world, "a", "alpha").await;
    let second_ready = rank_fixture(&world, "a", "alpha").await;
    for card in [first_ready, second_ready] {
        world
            .ok(
                "card.move",
                json!({"identity": "a", "operator": TOKEN, "card": card, "column": "Ready"}),
            )
            .await;
    }
    with_server(world, async |addr, token| {
        let browser = browser_headers(addr, token);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{browser}Cookie: {cookie}\r\n");
        let backlog = rank_params(second, first, "Backlog", "before");
        let before = rank_board(addr, &headers, "a").await;
        let body = call("card.rank", backlog.clone());
        status(&post(addr, "/rpc", &browser, &body).await, 401);
        let no_bearer = format!("Host: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\n");
        status(&post(addr, "/rpc", &no_bearer, &body).await, 401);
        let no_origin = format!("{}Cookie: {cookie}\r\n", auth(addr, token));
        status(&post(addr, "/rpc", &no_origin, &body).await, 403);
        for params in [
            json!({"identity": "a", "card": second, "before": first}),
            rank_params(second, first, "In progress", "before"),
        ] {
            let denied = browser_rpc(addr, &headers, "card.rank", params).await;
            assert_eq!(denied["error"]["code"], code::INVALID_PARAMS);
        }
        assert_eq!(rank_board(addr, &headers, "a").await, before);

        let ranked = browser_rpc(addr, &headers, "card.rank", backlog).await;
        assert_eq!(ranked["result"]["card"], second);
        let after = rank_board(addr, &headers, "a").await;
        assert_eq!(after[0]["card"], second);
        assert_eq!(after[1]["card"], first);
        assert_eq!(after[0]["column"], "Backlog");
        assert_eq!(after[2], before[2]);
        assert_eq!(after[3], before[3]);

        let ranked = browser_rpc(
            addr,
            &headers,
            "card.rank",
            rank_params(first_ready, second_ready, "Ready", "after"),
        )
        .await;
        assert_eq!(ranked["result"]["card"], first_ready);
        let ready = rank_board(addr, &headers, "a").await;
        assert_eq!(ready[0], after[0]);
        assert_eq!(ready[1], after[1]);
        assert_eq!(ready[2]["card"], second_ready);
        assert_eq!(ready[3]["card"], first_ready);
        assert_eq!(ready[3]["column"], "Ready");
    })
    .await;
}

#[tokio::test]
async fn board_place_http_requires_the_browser_write_credentials() {
    let world = World::with_queue("", true).await;
    let card = rank_fixture(&world, "a", "alpha").await;
    let unlinted = world
        .ok(
            "card.new",
            json!({"identity": "a", "repo": "alpha", "operator": TOKEN, "title": "Draft", "body": ""}),
        )
        .await["card"]
        .as_u64()
        .unwrap();
    with_server(world, async |addr, token| {
        let browser = browser_headers(addr, token);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{browser}Cookie: {cookie}\r\n");
        let request_for = async |card| {
            let detail = browser_rpc(
                addr,
                &headers,
                "card.show",
                json!({"identity": "a", "card": card}),
            )
            .await;
            let mut request = json!({
                "identity": "a", "card": card, "source": "Backlog",
                "source_guard": detail["result"]["placement_guard"], "target": {"type": "top"},
            });
            let preview = browser_rpc(addr, &browser, "card.ready_preview", request.clone()).await;
            assert_eq!(preview["result"]["card"], card, "{preview}");
            request["column"] = json!("Ready");
            request["ready_preview_guard"] = preview["result"]["guard"].clone();
            request
        };
        let request = request_for(card).await;
        let body = call("card.place", request.clone());
        let before = rank_board(addr, &headers, "a").await;
        status(&post(addr, "/rpc", &browser, &body).await, 401);
        let no_bearer = format!("Host: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\n");
        status(&post(addr, "/rpc", &no_bearer, &body).await, 401);
        let wrong_origin = format!(
            "{}Origin: https://example.invalid\r\nCookie: {cookie}\r\n",
            auth(addr, token)
        );
        status(&post(addr, "/rpc", &wrong_origin, &body).await, 403);
        let mut supplied_operator = request.clone();
        supplied_operator["operator"] = json!(TOKEN);
        let denied = browser_rpc(addr, &headers, "card.place", supplied_operator).await;
        assert_eq!(denied["error"]["code"], code::INVALID_PARAMS);
        let mut without_preview = request.clone();
        without_preview
            .as_object_mut()
            .unwrap()
            .remove("ready_preview_guard");
        let denied = browser_rpc(addr, &headers, "card.place", without_preview).await;
        assert_eq!(denied["error"]["code"], code::CONFLICT);
        assert_eq!(rank_board(addr, &headers, "a").await, before);

        let lint = browser_rpc(addr, &headers, "card.place", request_for(unlinted).await).await;
        assert_eq!(lint["error"]["code"], code::FAILED);
        assert_eq!(lint["error"]["data"][0]["severity"], "error");
        let placed = browser_rpc(addr, &headers, "card.place", request.clone()).await;
        assert_eq!(placed["result"]["card"], card);
        let stale = browser_rpc(addr, &headers, "card.place", request).await;
        assert_eq!(stale["error"]["code"], code::CONFLICT);
        assert!(
            stale["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Refresh")
        );
    })
    .await;
}

async fn history_card(world: &World, column: CardColumn, body: &str, at_ms: i64) -> u64 {
    let card = world
        .ok(
            "card.new",
            json!({
                "identity": "a", "operator": TOKEN, "repo": "alpha",
                "title": "Synthetic history", "body": body,
            }),
        )
        .await["card"]
        .as_u64()
        .unwrap();
    world.state.identities["a"]
        .store
        .writer()
        .write(vec![Write::CardMoved {
            card,
            column,
            note: None,
            actor: CardActor::Bosun,
            at_ms,
        }])
        .await
        .unwrap();
    card
}

fn archive_params(detail: &Value, archived: bool) -> Value {
    json!({
        "identity": "a", "card": detail["card"], "archived": archived, "guard": detail["placement_guard"],
    })
}

async fn history_detail(addr: SocketAddr, headers: &str, card: u64) -> Value {
    browser_rpc(
        addr,
        headers,
        "card.show",
        json!({"identity": "a", "card": card}),
    )
    .await["result"]
        .clone()
}

async fn claim_history_item(world: &World, card: u64) {
    let served = &world.state.identities["a"];
    let repo = &served.repos.snapshot().list[0].1;
    let item = bosun_core::ItemId::new(format!("alpha#{card}"));
    let step = bosun_core::step(
        &bosun_core::Item::new(item.clone()),
        &bosun_core::Event::Claim,
        &bosun_core::Ctx::at(110),
    )
    .unwrap();
    served
        .store
        .writer()
        .write(vec![
            Write::Item(bosun_store::NewItem {
                item,
                name: "alpha".into(),
                repo: repo.key.clone(),
                card_key: Some(card.to_string()),
                at_ms: 110,
            }),
            Write::Transition {
                stepped: step,
                at_ms: 110,
            },
        ])
        .await
        .unwrap();
}

#[tokio::test]
async fn history_archive_refuses_stale_and_ineligible_cards() {
    let world = World::with_queue("", true).await;
    let done = history_card(&world, CardColumn::Done, "Completed work.", 100).await;
    let observed = world
        .ok("card.show", json!({"identity": "a", "card": done}))
        .await;
    world
        .ok(
            "card.edit",
            json!({"identity": "a", "operator": TOKEN, "card": done, "title": "Edited elsewhere"}),
        )
        .await;
    let mut ineligible = Vec::new();
    for column in [
        CardColumn::Backlog,
        CardColumn::Ready,
        CardColumn::InProgress,
        CardColumn::Verify,
    ] {
        ineligible.push(history_card(&world, column, "Unfinished work.", 100).await);
    }
    let claimed = history_card(
        &world,
        CardColumn::Done,
        "Claimed work with a stale column.",
        100,
    )
    .await;
    claim_history_item(&world, claimed).await;
    ineligible.push(claimed);
    let archived_ready =
        history_card(&world, CardColumn::Ready, "Legacy archived Ready.", 100).await;
    world
        .ok(
            "card.archive",
            json!({"identity": "a", "operator": TOKEN, "card": archived_ready, "archived": true}),
        )
        .await;

    with_server(world, async |addr, token| {
        let browser = browser_headers(addr, token);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{browser}Cookie: {cookie}\r\n");
        let stale = archive_params(&observed, true);
        status(
            &post(addr, "/rpc", &browser, &call("card.archive", stale.clone())).await,
            401,
        );
        let mut bypass = stale.clone();
        bypass.as_object_mut().unwrap().remove("guard");
        let refused = browser_rpc(addr, &headers, "card.archive", bypass).await;
        assert_eq!(refused["error"]["code"], code::INVALID_PARAMS);
        let mut supplied_operator = stale.clone();
        supplied_operator["operator"] = json!(TOKEN);
        let refused = browser_rpc(addr, &headers, "card.archive", supplied_operator).await;
        assert_eq!(refused["error"]["code"], code::INVALID_PARAMS);

        let refused = browser_rpc(addr, &headers, "card.archive", stale).await;
        assert_eq!(refused["error"]["code"], code::CONFLICT, "{refused}");
        let current = history_detail(addr, &headers, done).await;
        assert_eq!(current["title"], "Edited elsewhere");
        assert!(current["archived_ms"].is_null());

        for card in ineligible {
            let detail = history_detail(addr, &headers, card).await;
            let refused = browser_rpc(
                addr,
                &headers,
                "card.archive",
                archive_params(&detail, true),
            )
            .await;
            assert_eq!(refused["error"]["code"], code::CONFLICT, "{detail}");
            assert_eq!(history_detail(addr, &headers, card).await, detail);
        }
        let legacy = history_detail(addr, &headers, archived_ready).await;
        let refused = browser_rpc(
            addr,
            &headers,
            "card.archive",
            archive_params(&legacy, false),
        )
        .await;
        assert_eq!(refused["error"]["code"], code::CONFLICT);
        assert_eq!(history_detail(addr, &headers, archived_ready).await, legacy);
    })
    .await;
}

#[tokio::test]
async fn history_restore_preserves_done_card_across_paged_views() {
    let world = World::with_queue("", true).await;
    let blocker = history_card(&world, CardColumn::Done, "Completed prerequisite.", 200).await;
    let body =
        format!("Completed task.\n\n```bosun\nverdict = 'true'\nblocked-by = [{blocker}]\n```\n");
    let card = history_card(&world, CardColumn::Done, &body, 100).await;
    with_server(world, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let done = json!({"identity": "a", "repo": "alpha", "column": "Done", "limit": 1});
        let archived = json!({"identity": "a", "repo": "alpha", "archived": true, "limit": 1});
        let read_page =
            async |params| browser_rpc(addr, &headers, "card.page", params).await["result"].clone();
        let first = read_page(done.clone()).await;
        assert_eq!(first["total"], 2);
        assert_eq!(first["rows"][0]["card"], blocker);
        let mut next = done.clone();
        next["cursor"] = first["next_cursor"].clone();
        let second = read_page(next.clone()).await;
        assert_eq!(second["rows"][0]["card"], card);
        assert_eq!(second["rows"][0]["completed_ms"], 100);
        let original = history_detail(addr, &headers, card).await;
        assert_eq!(original["blocked_by"], json!([blocker]));
        let archive = archive_params(&original, true);
        let result = browser_rpc(addr, &headers, "card.archive", archive.clone()).await;
        assert_eq!(result["result"]["card"], card);
        let replay = browser_rpc(addr, &headers, "card.archive", archive).await;
        assert_eq!(replay["error"]["code"], code::CONFLICT);
        assert_eq!(read_page(done.clone()).await["total"], 1);
        let archived_page = read_page(archived.clone()).await;
        assert_eq!(archived_page["total"], 1);
        assert_eq!(archived_page["rows"][0]["card"], card);
        assert_eq!(archived_page["rows"][0]["completed_ms"], 100);

        let hidden = history_detail(addr, &headers, card).await;
        let restore = archive_params(&hidden, false);
        let result = browser_rpc(addr, &headers, "card.archive", restore).await;
        assert_eq!(result["result"]["card"], card);
        let restored = history_detail(addr, &headers, card).await;
        assert_eq!(restored["column"], "Done");
        assert_eq!(restored["card"], card);
        assert_eq!(restored["blocked_by"], original["blocked_by"]);
        assert!(restored["archived_ms"].is_null());
        assert_eq!(read_page(archived).await["total"], 0);
        let first = read_page(done).await;
        assert_eq!(first["total"], 2);
        next["cursor"] = first["next_cursor"].clone();
        let restored_page = read_page(next).await;
        assert_eq!(restored_page["rows"][0]["card"], second["rows"][0]["card"]);
        assert_eq!(
            restored_page["rows"][0]["completed_ms"],
            second["rows"][0]["completed_ms"]
        );
    })
    .await;
}
