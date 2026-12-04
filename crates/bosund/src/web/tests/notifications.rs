//! Routing previews read synthetic repositories, channels and delivery state through HTTP.

use std::collections::BTreeMap;

use bosun_api::notify::REPO_BATCH_RESULT;
use bosun_store::{BatchCheckCommit, BatchCheckOutcome, NewChannel, NewNotice, Reader, Write};

use super::*;

const PREVIEW: &str = method::NotificationRoutingPreview::NAME;
const NEEDS_YOU: &str = "needs_you";

async fn read_preview(
    addr: SocketAddr,
    token: &str,
    identity: &str,
    repo: &str,
    event: &str,
) -> Value {
    read_rpc(
        addr,
        token,
        PREVIEW,
        json!({"identity": identity, "repo": repo, "event": event}),
    )
    .await
}

async fn add_route(world: &World, identity: &str, name: &str, event: &str, destination: &str) {
    world
        .ok(
            method::NotifyChannelAdd::NAME,
            json!({
                "operator": TOKEN, "identity": identity, "name": name, "kind": "webhook",
                "params": {"url": destination}, "secret": "synthetic-signing-key",
                "events": [event], "min_gap_s": 3600
            }),
        )
        .await;
}

fn notice(repo: &str, key: &str, now: i64) -> Write {
    Write::NoticeQueued(NewNotice {
        key: key.to_owned(),
        event: NEEDS_YOU.to_owned(),
        repo: repo.to_owned(),
        item: None,
        facts: BTreeMap::from([("reason".to_owned(), "synthetic-private-payload".to_owned())]),
        at_ms: now,
    })
}

async fn admitted(reader: &Reader, channels: &[&str], repo: &str, event: &str) -> Vec<String> {
    let mut names = Vec::new();
    for name in channels {
        if reader
            .pending_notices(name)
            .await
            .unwrap()
            .iter()
            .any(|row| row.repo == repo && row.event == event)
        {
            names.push((*name).to_owned());
        }
    }
    names
}

#[tokio::test]
async fn notification_routing_preview_matches_admission_for_each_repo_and_event() {
    let world = World::with_repos(
        "[repo.alpha.post_batch]\ncommand = 'echo synthetic'\n",
        true,
        &[("alpha", "a"), ("standby", "a"), ("beta", "b")],
    )
    .await;
    let served = &world.state.identities["a"];
    served.notify.stop().await;
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/fixture", target.local_addr().unwrap());
    add_route(&world, "a", "attention", NEEDS_YOU, &url).await;
    add_route(&world, "a", "batch", REPO_BATCH_RESULT, &url).await;
    add_route(&world, "a", "removed", NEEDS_YOU, &url).await;
    world
        .ok(
            method::NotifyChannelRemove::NAME,
            json!({
                "operator": TOKEN, "identity": "a", "name": "removed"
            }),
        )
        .await;

    let config = world.config();
    let now = crate::executor::now_ms();
    let writer = served.store.writer();
    let reader = served.store.reader().clone();
    writer
        .write(vec![
            notice("alpha", "alpha-attention", now),
            notice("standby", "standby-attention", now),
        ])
        .await
        .unwrap();

    // Only the opted-in repository remembers its local landings for exact-batch admission.
    let commit = BatchCheckCommit::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let alpha_path = &config.repos["alpha"].key;
    writer
        .write(vec![Write::BatchCheckCandidate {
            repo: "alpha".to_owned(),
            path: alpha_path.clone(),
            commit,
        }])
        .await
        .unwrap();
    let standby = writer
        .admit_batch_check("standby", &config.repos["standby"].key, now)
        .await
        .unwrap();
    assert!(standby.is_none());
    let (_, batch) = writer
        .admit_batch_check("alpha", alpha_path, now)
        .await
        .unwrap()
        .unwrap();
    assert!(writer.start_batch_check(&batch, now).await.unwrap());
    assert!(
        writer
            .finish_batch_check(
                &batch,
                now + 1,
                BatchCheckOutcome::Passed,
                "synthetic-unreturned-output"
            )
            .await
            .unwrap()
    );

    with_server(world, async |addr, token| {
        for (repo, event, eligible) in [
            ("alpha", NEEDS_YOU, vec!["attention"]),
            ("standby", NEEDS_YOU, vec!["attention"]),
            ("alpha", REPO_BATCH_RESULT, vec!["batch"]),
            ("standby", REPO_BATCH_RESULT, vec![]),
        ] {
            let names = &["attention", "batch", "removed"];
            let before = admitted(&reader, names, repo, event).await;
            assert_eq!(before, eligible);
            let reply = read_preview(addr, token, "a", repo, event).await;
            let routes = reply["result"]["channels"].as_array().unwrap();
            assert_eq!(routes.len(), 2);
            let eligible_names = routes
                .iter()
                .filter(|row| row["state"] == "eligible")
                .map(|row| row["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(eligible_names, before, "{repo} {event}");
            assert_eq!(admitted(&reader, names, repo, event).await, before);
        }
        let opted_out = read_preview(addr, token, "a", "standby", REPO_BATCH_RESULT).await;
        assert_eq!(
            opted_out["result"]["channels"][1]["state"],
            "repo_opted_out"
        );
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), target.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn notification_routing_preview_is_scoped_sanitized_and_read_only() {
    let world = World::with_queue("", true).await;
    let served = &world.state.identities["a"];
    served.notify.stop().await;
    world.state.identities["b"].notify.stop().await;
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!(
        "http://{}/private-address?secret=private-query",
        target.local_addr().unwrap()
    );
    add_route(&world, "a", "hook", NEEDS_YOU, &url).await;
    add_route(&world, "b", "foreign-channel", NEEDS_YOU, &url).await;
    let now = crate::executor::now_ms();
    let writer = served.store.writer();
    let reader = served.store.reader().clone();
    writer
        .write(vec![notice("alpha", "prior-notice", now)])
        .await
        .unwrap();
    let sent = reader.pending_notices("hook").await.unwrap()[0].id;
    writer
        .write(vec![
            Write::NoticesSent {
                ids: vec![sent],
                at_ms: now,
            },
            Write::ChannelAdded(NewChannel {
                name: "missing".to_owned(),
                kind: "telegram".to_owned(),
                params: BTreeMap::from([("chat".to_owned(), "-1001234567899".to_owned())]),
                events: vec![NEEDS_YOU.to_owned()],
                min_gap_ms: 0,
                secret_entry: "synthetic-private-entry".to_owned(),
                at_ms: now,
            }),
            notice("alpha", "pending-notice", now),
        ])
        .await
        .unwrap();
    let pending = reader.pending_notices("hook").await.unwrap();
    let missing = reader.pending_notices("missing").await.unwrap();

    with_server(world, async |addr, token| {
        let request = call(
            PREVIEW,
            json!({"identity": "a", "repo": "alpha", "event": NEEDS_YOU}),
        );
        status(
            &post(addr, "/rpc", &format!("Host: {addr}\r\n"), &request).await,
            401,
        );
        let headers = format!("{}Origin: https://example.invalid\r\n", auth(addr, token));
        status(&post(addr, "/rpc", &headers, &request).await, 403);

        let response = read_preview(addr, token, "a", "alpha", NEEDS_YOU).await;
        assert_eq!(
            response["result"],
            json!({"identity": "a", "repo": "alpha", "event": NEEDS_YOU, "channels": [
                {"name": "hook", "kind": "webhook", "state": "eligible", "hold": "minimum_gap"},
                {"name": "missing", "kind": "telegram", "state": "missing_credential", "hold": null}
            ]})
        );
        for (identity, repo, event, expected) in [
            ("a", "alpha", "private-event", code::INVALID_PARAMS),
            ("a", "private-repo", NEEDS_YOU, code::NOT_FOUND),
            ("a", "beta", NEEDS_YOU, code::NOT_FOUND),
            ("b", "alpha", NEEDS_YOU, code::NOT_FOUND),
            (
                "private-identity",
                "alpha",
                NEEDS_YOU,
                code::UNKNOWN_IDENTITY,
            ),
        ] {
            let failure = read_preview(addr, token, identity, repo, event).await;
            assert_eq!(failure["error"]["code"], expected);
            assert!(!failure.to_string().contains("private-"));
        }
        assert_eq!(reader.pending_notices("hook").await.unwrap(), pending);
        assert_eq!(reader.pending_notices("missing").await.unwrap(), missing);
        let summaries = reader.channel_outboxes().await.unwrap();
        assert_eq!((summaries[0].sent, summaries[0].dropped), (1, 0));
        assert_eq!((summaries[1].sent, summaries[1].dropped), (0, 0));
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), target.accept())
            .await
            .is_err()
    );
}
