//! Exercise batch status discovery, validation and the projection of native replies.

use super::*;

const PASSED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TIP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn unchecked_tip() -> Value {
    json!({"current_commit": TIP, "state": {"type": "unchecked"}})
}

#[tokio::test]
async fn board_batch_status_keeps_a_historical_pass_separate_from_the_tip() {
    let pass = json!({
        "commit": PASSED, "state": {"type": "passed"},
        "queued_ms": 1, "started_ms": 2, "ended_ms": 3, "diagnostic": OPERATOR,
    });
    let mut current = unchecked_tip();
    current["last_attempt"] = pass.clone();
    current["last_successful_commit"] = json!(PASSED);
    let fake = Fake::new([vec![
        Reply::Value(current),
        Reply::Value(json!({
            "commit": PASSED, "check": pass, "last_attempt": pass,
            "last_successful_commit": PASSED,
        })),
        Reply::Value(json!({"commit": TIP})),
    ]]);
    let (mut host, task) = host(&fake);
    let current = call(&mut host, BATCH_STATUS, json!({"repo": "demo"})).await;
    assert_eq!(
        structured(&current),
        &json!({
            "repo": "demo", "commit": TIP, "state": {"type": "unchecked"},
            "last_successful_commit": PASSED,
        }),
        "the historical pass must stay separate from the unchecked tip"
    );
    let exact = call(
        &mut host,
        BATCH_STATUS,
        json!({"repo": "demo", "commit": PASSED.to_ascii_uppercase()}),
    )
    .await;
    assert_eq!(
        structured(&exact),
        &json!({
            "repo": "demo", "commit": PASSED, "state": {"type": "checked"},
            "check": {"state": {"type": "passed"}, "queued_ms": 1, "started_ms": 2, "ended_ms": 3},
            "last_successful_commit": PASSED,
        })
    );
    let sibling = call(
        &mut host,
        BATCH_STATUS,
        json!({"repo": "sibling", "commit": TIP}),
    )
    .await;
    assert_eq!(
        structured(&sibling),
        &json!({"repo": "sibling", "commit": TIP, "state": {"type": "unchecked"}})
    );

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        fake.calls.lock().unwrap().as_slice(),
        [
            ("hello".to_owned(), json!({})),
            (
                "status.batch_check_current".to_owned(),
                json!({"identity": IDENTITY, "repo": "demo"})
            ),
            (
                "status.batch_check".to_owned(),
                json!({
                    "identity": IDENTITY, "repo": "demo", "commit": PASSED.to_ascii_uppercase(),
                })
            ),
            (
                "status.batch_check".to_owned(),
                json!({"identity": IDENTITY, "repo": "sibling", "commit": TIP})
            ),
        ]
    );
}

#[tokio::test]
async fn board_batch_status_rejects_an_identity_override() {
    let fake = Fake::new([vec![Reply::Value(unchecked_tip())]]);
    let (mut host, task) = host(&fake);
    let refused = call(
        &mut host,
        BATCH_STATUS,
        json!({"repo": "demo", "identity": "other"}),
    )
    .await;
    assert_eq!(refused["error"]["code"], code::INVALID_PARAMS, "{refused}");
    assert!(fake.calls.lock().unwrap().is_empty());
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_batch_status_publishes_a_strict_schema_and_sanitizes_refusals() {
    let fake = Fake::new([vec![
        Reply::Error(ErrorObject::new(code::NOT_FOUND, OPERATOR)),
        Reply::Error(ErrorObject::new(code::NOT_FOUND, OPERATOR)),
    ]]);
    let (mut host, task) = host(&fake);
    let listed = request(&mut host, "tools/list", json!({})).await;
    let tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "board_batch_status")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let schema = &tool["inputSchema"];
    assert_eq!(schema["required"], json!(["repo"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"].as_object().unwrap().len(), 2);
    assert_eq!(schema["properties"]["repo"]["minLength"], 1);
    assert_eq!(schema["properties"]["commit"]["type"], "string");
    assert!(schema["properties"]["commit"]["pattern"].is_string());

    for args in [
        json!({}),
        json!({"repo": ""}),
        json!({"repo": 7}),
        json!({"repo": "demo", "limit": 1}),
        json!({"repo": "demo", "commit": "abc123"}),
        json!({"repo": "demo", "commit": "HEAD"}),
        json!({"repo": "demo", "commit": format!("{}z", &PASSED[..39])}),
        json!({"repo": "demo", "commit": format!("{PASSED}\n")}),
        json!({"repo": "demo", "commit": null}),
    ] {
        let refused = call(&mut host, BATCH_STATUS, args.clone()).await;
        assert_eq!(
            refused["error"]["code"],
            code::INVALID_PARAMS,
            "{args}: {refused}"
        );
    }
    assert!(fake.calls.lock().unwrap().is_empty());

    for args in [
        json!({"repo": "unconfigured"}),
        json!({"repo": "unconfigured", "commit": PASSED}),
    ] {
        let refused = call(&mut host, BATCH_STATUS, args).await;
        assert_eq!(
            tool_error(&refused),
            "There is no repository with that name for the configured identity."
        );
        assert!(refused["result"].get("structuredContent").is_none());
    }
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_batch_status_reconnects_after_a_stalled_read() {
    let deadline = Duration::from_millis(100);
    let fake = Fake::new([vec![Reply::Stall], vec![Reply::Value(unchecked_tip())]]);
    let (mut host, task) = host_with(
        &fake,
        &[],
        || panic!("read-only mode used the token"),
        deadline,
    );
    let started = tokio::time::Instant::now();
    let timed_out = tokio::time::timeout(
        Duration::from_secs(1),
        call(&mut host, BATCH_STATUS, json!({"repo": "demo"})),
    )
    .await
    .expect("the stalled batch status read must respect the board deadline");
    assert!(tool_error(&timed_out).contains("in time"), "{timed_out}");
    assert!(started.elapsed() >= deadline);

    let retried = call(&mut host, BATCH_STATUS, json!({"repo": "demo"})).await;
    assert_eq!(structured(&retried)["commit"], TIP);
    drop(host);
    task.await.unwrap().unwrap();
    let calls = fake.calls.lock().unwrap();
    let names: Vec<_> = calls.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        names,
        [
            "hello",
            "status.batch_check_current",
            "hello",
            "status.batch_check_current"
        ]
    );
}
