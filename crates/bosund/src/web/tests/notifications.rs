//! Notification reads over HTTP backed by synthetic repositories, channels and outbox entries.

use std::collections::BTreeMap;

use bosun_api::notify::REPO_BATCH_RESULT;
use bosun_store::{BatchCheckCommit, BatchCheckOutcome, NewChannel, NewNotice, Reader, Write};

use super::*;

const PREVIEW: &str = method::NotificationRoutingPreview::NAME;
const HISTORY: &str = method::NotificationHistory::NAME;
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

fn history_channel(url: &str, now: i64) -> Write {
    Write::ChannelAdded(NewChannel {
        name: "history-fixture".to_owned(),
        kind: "webhook".to_owned(),
        params: BTreeMap::from([("url".to_owned(), url.to_owned())]),
        events: [NEEDS_YOU, "repo_paused", REPO_BATCH_RESULT, "private-event"]
            .map(str::to_owned)
            .to_vec(),
        min_gap_ms: 0,
        secret_entry: "synthetic-private-entry".to_owned(),
        at_ms: now,
    })
}

fn history_notice(repo: &str, event: &str, key: &str, item: Option<&str>, now: i64) -> Write {
    Write::NoticeQueued(NewNotice {
        key: key.to_owned(),
        event: event.to_owned(),
        repo: repo.to_owned(),
        item: item.map(str::to_owned),
        facts: BTreeMap::from([("reason".to_owned(), "synthetic-private-payload".to_owned())]),
        at_ms: now,
    })
}

async fn read_history(addr: SocketAddr, token: &str, identity: &str, repo: &str) -> Value {
    read_rpc(
        addr,
        token,
        HISTORY,
        json!({"identity": identity, "repo": repo}),
    )
    .await
}

#[tokio::test]
async fn notification_history_scoped_to_identity_repository_and_supported_events() {
    let world = World::with_repos(
        "",
        true,
        &[
            ("alpha", "a"),
            ("standby", "a"),
            ("empty", "a"),
            ("beta", "b"),
        ],
    )
    .await;
    let a = &world.state.identities["a"];
    let b = &world.state.identities["b"];
    a.notify.stop().await;
    b.notify.stop().await;
    let now = crate::executor::now_ms();
    let destination = "http://127.0.0.1:1/synthetic-private-destination";
    let mut rows = vec![
        history_channel(destination, now),
        history_notice("alpha", NEEDS_YOU, "alpha-card", Some("alpha#1"), now),
    ];
    for card in 1..=25 {
        rows.push(history_notice(
            "standby",
            NEEDS_YOU,
            &format!("standby-card-{card}"),
            Some(&format!("standby#{card}")),
            now + 1,
        ));
        rows.push(history_notice(
            "standby",
            "private-event",
            &format!("private-event-{card}"),
            None,
            now + 2,
        ));
    }
    a.store.writer().write(rows).await.unwrap();
    b.store
        .writer()
        .write(vec![
            history_channel(destination, now),
            history_notice("beta", NEEDS_YOU, "beta-card", Some("beta#31"), now + 3),
            history_notice(
                "alpha",
                NEEDS_YOU,
                "foreign-card",
                Some("alpha#99"),
                now + 4,
            ),
        ])
        .await
        .unwrap();

    with_server(world, async |addr, token| {
        let alpha = read_history(addr, token, "a", "alpha").await;
        let rows = alpha["result"]["entries"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "only the selected repository's rows belong in history"
        );
        assert_eq!(rows[0]["reference"]["card"], "1");
        let standby = read_history(addr, token, "a", "standby").await;
        let rows = standby["result"]["entries"].as_array().unwrap();
        assert_eq!(rows.len(), 20);
        for (row, card) in rows.iter().zip((6..=25).rev()) {
            assert_eq!(row["event"], NEEDS_YOU);
            assert_eq!(row["reference"]["card"], card.to_string());
        }
        let beta = read_history(addr, token, "b", "beta").await;
        assert_eq!(beta["result"]["entries"].as_array().unwrap().len(), 1);
        assert_eq!(beta["result"]["entries"][0]["reference"]["card"], "31");
        let empty = read_history(addr, token, "a", "empty").await;
        assert_eq!(
            empty["result"],
            json!({"identity": "a", "repo": "empty", "entries": []})
        );
        for (identity, repo, expected) in [
            ("b", "alpha", code::NOT_FOUND),
            ("a", "beta", code::NOT_FOUND),
            ("a", "missing", code::NOT_FOUND),
            ("missing", "alpha", code::UNKNOWN_IDENTITY),
        ] {
            let reply = read_history(addr, token, identity, repo).await;
            assert_eq!(reply["error"]["code"], expected);
            assert!(reply.get("result").is_none());
        }
        let unscoped = read_rpc(addr, token, HISTORY, json!({"identity": "a"})).await;
        assert_eq!(unscoped["error"]["code"], code::INVALID_PARAMS);
    })
    .await;
}

#[tokio::test]
async fn notification_history_scoped_to_safe_retained_delivery_state() {
    let world = World::with_queue("", true).await;
    let served = &world.state.identities["a"];
    served.notify.stop().await;
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let destination = format!(
        "http://{}/synthetic-private-destination",
        target.local_addr().unwrap()
    );
    let now = crate::executor::now_ms();
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let batch_key = format!("{REPO_BATCH_RESULT}:1:{sha}:passed");
    let short_batch_key = "repo_batch_result:1:abc:failed";
    let writer = served.store.writer();
    let reader = served.store.reader().clone();
    writer
        .write(vec![
            history_channel(&destination, now),
            history_notice(
                "alpha",
                NEEDS_YOU,
                "private-sent-key",
                Some("alpha#12"),
                now,
            ),
            history_notice("alpha", "repo_paused", "dropped", None, now + 1),
            history_notice(
                "alpha",
                NEEDS_YOU,
                "delayed",
                Some("synthetic-private-item#30"),
                now + 5,
            ),
            history_notice("alpha", REPO_BATCH_RESULT, &batch_key, None, now + 4),
            history_notice("alpha", REPO_BATCH_RESULT, short_batch_key, None, now + 3),
        ])
        .await
        .unwrap();
    let pending = reader.pending_notices("history-fixture").await.unwrap();
    let id = |key| pending.iter().find(|row| row.key == key).unwrap().id;
    writer
        .write(vec![
            Write::NoticesFailed {
                ids: vec![id("private-sent-key"), id("dropped")],
                error: "synthetic-private-prior-failure".to_owned(),
                at_ms: now + 2,
                retry_at_ms: now + 90,
            },
            Write::NoticesSent {
                ids: vec![id("private-sent-key")],
                at_ms: now + 6,
            },
            Write::NoticesDropped {
                ids: vec![id("dropped")],
                why: "synthetic-private-terminal-error".to_owned(),
                at_ms: now + 6,
            },
            Write::NoticesFailed {
                ids: vec![id("delayed")],
                error: "synthetic-private-remote-error".to_owned(),
                at_ms: now + 7,
                retry_at_ms: now + 120,
            },
        ])
        .await
        .unwrap();
    let pending = reader.pending_notices("history-fixture").await.unwrap();
    with_server(world, async |addr, token| {
        for _ in 0..2 {
            let reply = read_history(addr, token, "a", "alpha").await;
            assert!(!reply.to_string().contains("synthetic-private-"), "private notice data escaped the projection");
            assert_eq!(
                reply["result"],
                json!({"identity": "a", "repo": "alpha", "entries": [
                    {"event": "repo_paused", "at_ms": now + 6, "outcome": "suppressed"},
                    {"event": NEEDS_YOU, "at_ms": now + 6, "outcome": "sent",
                     "reference": {"type": "card", "card": "12"}},
                    {"event": NEEDS_YOU, "at_ms": now + 5, "outcome": "pending", "retry_at_ms": now + 120},
                    {"event": REPO_BATCH_RESULT, "at_ms": now + 4, "outcome": "pending",
                     "reference": {"type": "commit", "sha": sha}},
                    {"event": REPO_BATCH_RESULT, "at_ms": now + 3, "outcome": "pending"}
                ]})
            );
        }
        assert_eq!(reader.pending_notices("history-fixture").await.unwrap(), pending);
        let summaries = reader.channel_outboxes().await.unwrap();
        assert_eq!((summaries[0].pending, summaries[0].sent, summaries[0].dropped), (3, 1, 1));
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), target.accept())
            .await
            .is_err()
    );
}
