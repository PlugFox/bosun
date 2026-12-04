//! The MCP contract for an exact, compact card read on a private daemon connection.

use super::*;

#[tokio::test]
async fn board_card_summary_projects_an_exact_card_from_a_large_import() {
    let mut imported = imported_board(600).swap_remove(421);
    let dependencies: Vec<_> = [36, 2, 31, 9, 5, 4, 10, 12, 7, 11]
        .into_iter()
        .map(|card| json!({"card": card, "column": "Done", "archived": card == 36}))
        .collect();
    let verdict = json!({"attempt": 2, "result": "pass"});
    imported.as_object_mut().unwrap().extend(
        json!({
            "body": "synthetic card text".repeat(24_000),
            "origin": "import", "revision": 3, "created_ms": 1, "updated_ms": 2,
            "blocked_by": [36, 2, 31, 9, 5, 4, 10, 12, 7, 11, 45],
            "history": (0..600).map(|id| json!({"id": id, "kind": "edited", "actor": "user",
                "detail_json": "synthetic history", "at_ms": id})).collect::<Vec<_>>(),
            "journal": [{"id": 1, "author": "user", "body": "synthetic comment",
                "created_ms": 1, "updated_ms": 1}],
            "daemon_comments": [{"key": "report", "body": "synthetic transcript"}],
            "run": {"attempt": 2, "last_verdict": verdict, "needs_you_reason": "synthetic diagnostic"},
            "last_verdict": verdict, "dependencies": dependencies, "dependencies_truncated": true
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let fake = Fake::new([vec![
        Reply::Value(imported.clone()),
        Reply::Value(imported.clone()),
    ]]);
    let (mut host, task) = host(&fake);
    let response = call(
        &mut host,
        SUMMARY,
        json!({"card": "C-422", "repo": "demo-2"}),
    )
    .await;
    let result = structured(&response);
    assert!(
        result["card"].get("body").is_none(),
        "summary contains the card body"
    );
    assert_eq!(
        result,
        &json!({"identity": IDENTITY, "card": {
            "card": 422, "title": imported["title"], "column": imported["column"], "repo": "demo-2",
            "last_verdict": verdict, "dependencies": dependencies, "dependencies_truncated": true
        }})
    );

    let full = call(&mut host, SHOW, json!({"card": 422})).await;
    let full = &structured(&full)["card"];
    assert_eq!(full["body"], imported["body"]);
    assert_eq!(full["history"].as_array().unwrap().len(), 600);
    assert_eq!(full["issue"], imported["issue"]);

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            (
                "card.summary".to_owned(),
                json!({"identity": IDENTITY, "card": 422, "repo": "demo-2"})
            ),
            (
                "card.show".to_owned(),
                json!({"identity": IDENTITY, "card": 422})
            ),
        ]
    );
}

#[tokio::test]
async fn board_card_summary_asserts_repository_and_pins_identity() {
    let fake = Fake::new([vec![
        Reply::Refuse,
        Reply::Error(ErrorObject::new(code::UNKNOWN_IDENTITY, OPERATOR)),
    ]]);
    let (mut host, task) = host(&fake);
    for args in [
        json!({"card": 7, "identity": "other"}),
        json!({"card": "C-7 trailing text"}),
        json!({"card": 7, "repo": ""}),
        json!({"card": 7, "repo": null}),
    ] {
        let refused = call(&mut host, SUMMARY, args).await;
        assert_eq!(refused["error"]["code"], code::INVALID_PARAMS, "{refused}");
    }
    assert!(fake.calls.lock().unwrap().is_empty());

    let wrong_repo = call(&mut host, SUMMARY, json!({"card": 7, "repo": "other"})).await;
    assert_eq!(
        fake.calls.lock().unwrap()[1],
        (
            "card.summary".to_owned(),
            json!({"identity": IDENTITY, "card": 7, "repo": "other"})
        ),
        "the daemon must receive the repository assertion"
    );
    assert_eq!(
        tool_error(&wrong_repo),
        "There is no card with that id in this identity and repository."
    );
    assert!(wrong_repo["result"].get("structuredContent").is_none());
    let wrong_identity = call(&mut host, SUMMARY, json!({"card": 7})).await;
    assert!(tool_error(&wrong_identity).contains("does not serve the configured identity"));
    assert!(wrong_identity["result"].get("structuredContent").is_none());

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            (
                "card.summary".to_owned(),
                json!({"identity": IDENTITY, "card": 7, "repo": "other"})
            ),
            (
                "card.summary".to_owned(),
                json!({"identity": IDENTITY, "card": 7})
            ),
        ]
    );
}

#[tokio::test]
async fn board_card_summary_preserves_expired_and_unavailable_observations() {
    let card = |reason| {
        json!({
            "card": 7, "repo": "demo", "title": "Synthetic card", "column": "Ready",
            "ready_wait": {"reason": reason}, "dependencies": [], "dependencies_truncated": false
        })
    };
    let fake = Fake::new([vec![
        Reply::Value(card("stale")),
        Reply::Value(card("unavailable")),
        Reply::Error(ErrorObject::new(code::METHOD_NOT_FOUND, OPERATOR)),
    ]]);
    let (mut host, task) = host(&fake);
    for reason in ["stale", "unavailable"] {
        let response = call(&mut host, SUMMARY, json!({"card": "c-7"})).await;
        assert_eq!(
            structured(&response),
            &json!({"identity": IDENTITY, "card": card(reason)})
        );
    }
    let older = call(&mut host, SUMMARY, json!({"card": 7})).await;
    assert!(tool_error(&older).contains("board_show_card"));
    drop(host);
    task.await.unwrap().unwrap();
}
