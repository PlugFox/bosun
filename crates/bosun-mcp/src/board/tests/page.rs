//! Exercise page discovery, calls and errors through the stdio MCP wire.

use super::*;

fn done(card: u64) -> Value {
    json!({
        "card": card, "repo": "demo", "title": format!("Completed fixture {card}"),
        "column": "Done", "labels": [], "rank": card, "completed_ms": card
    })
}

#[tokio::test]
async fn board_follow_page_is_discoverable_by_older_clients() {
    let fake = Fake::new([vec![
        Reply::Value(json!({"rows": [], "total": 0})),
        Reply::Value(json!([row()])),
        Reply::Value(detail()),
    ]]);
    let (mut host, task) = host(&fake);
    let init = request(
        &mut host,
        "initialize",
        json!({"protocolVersion": "2024-11-05"}),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("without a cursor")
    );
    let listed = request(&mut host, "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    let page = tools.iter().find(|tool| tool["name"] == PAGE).unwrap();
    assert_eq!(page["annotations"]["readOnlyHint"], true);
    let schema = &page["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"].as_object().unwrap().len(), 7);
    assert_eq!(schema["properties"]["label"]["type"], "string");
    assert_eq!(schema["properties"]["limit"]["default"], 50);
    assert_eq!(schema["properties"]["limit"]["maximum"], 100);
    assert_eq!(schema["properties"]["archived"]["default"], false);
    assert!(fake.calls.lock().unwrap().is_empty());

    let first = call(&mut host, PAGE, json!({})).await;
    assert_eq!(
        structured(&first),
        &json!({"identity": IDENTITY, "rows": [], "total": 0})
    );
    let list = call(&mut host, LIST, json!({})).await;
    assert_eq!(
        structured(&list),
        &json!({"identity": IDENTITY, "cards": [row()]})
    );
    let show = call(&mut host, SHOW, json!({"card": "c-7"})).await;
    assert_eq!(
        structured(&show),
        &json!({"identity": IDENTITY, "card": detail()})
    );
    assert_eq!(
        fake.calls.lock().unwrap()[1],
        (
            "card.page".to_owned(),
            json!({
                "identity": IDENTITY, "include_repositories": false, "archived": false, "limit": 50
            })
        ),
    );
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_follow_page_preserves_cursor_and_filters() {
    let first_rows: Vec<_> = (2..=51).rev().map(done).collect();
    let first_page = json!({"rows": first_rows, "total": 51, "next_cursor": "opaque-fixture"});
    let last_page = json!({"rows": [done(1)], "total": 51});
    let mut archived = done(52);
    archived["archived_ms"] = json!(99);
    let archived_page = json!({"rows": [archived], "total": 1});
    let fake = Fake::new([vec![
        Reply::Value(first_page.clone()),
        Reply::Value(last_page.clone()),
        Reply::Value(archived_page.clone()),
    ]]);
    let (mut host, task) = host(&fake);
    let mut query = json!({
        "repo": "demo", "column": "Done", "search": " COMPLETED fixture ", "label": "run:pilot"
    });
    let first = call(&mut host, PAGE, query.clone()).await;
    let first_data = structured(&first);
    query["cursor"] = first_data["next_cursor"].clone();
    let second = call(&mut host, PAGE, query).await;
    let archived = call(
        &mut host,
        PAGE,
        json!({
            "repo": "demo", "column": "Done", "archived": true, "search": "c-52", "limit": 1
        }),
    )
    .await;
    for (answer, mut expected) in [
        (first_data, first_page),
        (structured(&second), last_page),
        (structured(&archived), archived_page),
    ] {
        expected["identity"] = json!(IDENTITY);
        assert_eq!(answer, &expected);
    }

    let first_params = json!({
        "identity": IDENTITY, "include_repositories": false, "repo": "demo", "column": "Done",
        "archived": false, "search": " COMPLETED fixture ", "label": "run:pilot", "limit": 50
    });
    let mut second_params = first_params.clone();
    second_params["cursor"] = json!("opaque-fixture");
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            ("card.page".to_owned(), first_params),
            ("card.page".to_owned(), second_params),
            (
                "card.page".to_owned(),
                json!({
                    "identity": IDENTITY, "include_repositories": false, "repo": "demo", "column": "Done",
                    "archived": true, "search": "c-52", "limit": 1
                })
            ),
        ]
    );
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_follow_page_rejects_identity_overrides() {
    let fake = Fake::new([vec![Reply::Value(json!({"rows": [], "total": 0}))]]);
    let (mut host, task) = host(&fake);
    for key in ["identity", "identity_name", "endpoint", "operator"] {
        let mut args = json!({});
        args[key] = json!("other");
        let refused = call(&mut host, PAGE, args).await;
        assert_eq!(
            refused["error"]["code"],
            code::INVALID_PARAMS,
            "{key}: {refused}"
        );
    }
    assert!(fake.calls.lock().unwrap().is_empty());
    let page = call(&mut host, PAGE, json!({})).await;
    assert_eq!(structured(&page)["identity"], IDENTITY);
    drop(host);
    task.await.unwrap().unwrap();
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "card.page");
    assert_eq!(calls[1].1["identity"], IDENTITY);
}

#[tokio::test]
async fn board_follow_page_explains_how_to_restart() {
    let fake = Fake::new([vec![
        Reply::Value(json!({"rows": [done(2)], "total": 2, "next_cursor": "fixture-cursor"})),
        Reply::Error(ErrorObject::new(code::INVALID_PARAMS, OPERATOR)),
        Reply::Error(ErrorObject::new(code::BOARD_PAGE_CHANGED, OPERATOR)),
        Reply::Value(json!({"rows": [done(1)], "total": 1})),
        Reply::Error(ErrorObject::new(code::METHOD_NOT_FOUND, OPERATOR)),
    ]]);
    let (mut host, task) = host(&fake);
    let query = json!({"column": "Done", "limit": 1});
    let first = call(&mut host, PAGE, query.clone()).await;
    let mut continuation = query.clone();
    continuation["cursor"] = structured(&first)["next_cursor"].clone();
    let mut changed = continuation.clone();
    changed["archived"] = json!(true);
    for (args, reason) in [
        (changed, "rejected this cursor"),
        (continuation, "board changed"),
    ] {
        let refused = call(&mut host, PAGE, args).await;
        let message = tool_error(&refused);
        assert!(
            message.contains(reason) && message.contains("without a cursor"),
            "{refused}"
        );
        assert!(message.len() < 200, "{refused}");
    }

    let restarted = call(&mut host, PAGE, query).await;
    assert_eq!(structured(&restarted)["rows"], json!([done(1)]));
    assert!(structured(&restarted).get("next_cursor").is_none());
    let old_daemon = call(&mut host, PAGE, json!({})).await;
    assert!(tool_error(&old_daemon).contains("board_list_cards"));
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_follow_page_enforces_bounds_and_argument_types() {
    let fake = Fake::new([vec![
        Reply::Value(json!({"rows": (1..=100).map(done).collect::<Vec<_>>(), "total": 100})),
        Reply::Value(json!({"rows": [done(2), done(1)], "total": 2})),
    ]]);
    let (mut host, task) = host(&fake);
    for args in [
        json!({"limit": 0}),
        json!({"limit": 101}),
        json!({"limit": 65_537}),
        json!({"limit": -1}),
        json!({"limit": 1.5}),
        json!({"limit": "1"}),
        json!({"archived": "true"}),
        json!({"repo": []}),
        json!({"column": false}),
        json!({"search": 7}),
        json!({"cursor": {"next_cursor": "fixture"}}),
        json!({"cursor": ""}),
        json!({"cursor": "x".repeat(PAGE_CURSOR_MAX + 1)}),
    ] {
        let refused = call(&mut host, PAGE, args).await;
        assert_eq!(refused["error"]["code"], code::INVALID_PARAMS, "{refused}");
        assert!(
            refused["error"]["message"].as_str().unwrap().len() < 200,
            "{refused}"
        );
    }
    assert!(fake.calls.lock().unwrap().is_empty());

    let max = call(&mut host, PAGE, json!({"limit": 100})).await;
    assert_eq!(structured(&max)["rows"].as_array().unwrap().len(), 100);
    let oversized = call(&mut host, PAGE, json!({"limit": 1})).await;
    assert!(tool_error(&oversized).contains("more rows than the requested page limit"));
    drop(host);
    task.await.unwrap().unwrap();
}
