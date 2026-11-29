//! The notification drainer (#9, "Delivery through the outbox") over the served state of
//! `notify_tests`: identities `a` (repository `alpha`) and `b` (`beta`), each with its own
//! store, credential store and drainer, and `fake` channels with their own sinks.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bosun_core::{Ctx, Event, Item, ItemId, State as ItemState, Stepped, step};
use bosun_store::{NewItem, NewNotice, Write};
use serde_json::json;

use crate::notify_tests::{TOKEN, World};

/// Long enough for many polls of the drainer (50 ms under `cfg(test)`).
const SETTLE: Duration = Duration::from_millis(1_000);

/// Adds the `fake` channel `ops` of `identity` for `needs_you`, writing to `sink`, with no
/// minimum gap; `fail` failed sends first.
async fn channel(world: &World, identity: &str, sink: &str, fail: u32) {
    world
        .ok(
            "notify.channel.add",
            json!({
                "operator": TOKEN,
                "identity": identity,
                "name": "ops",
                "kind": "fake",
                "params": {"sink": sink, "fail": fail.to_string()},
                "events": ["needs_you"],
                "min_gap_s": 0,
            }),
        )
        .await;
}

/// Registers card 1 of `repo` in `identity`'s store and sends it to Needs you (lint) at its
/// claim; returns the lint transition.
pub(crate) async fn needs_you(world: &World, identity: &str, repo: &str) -> Stepped {
    let served = &world.state.identities[identity];
    let repos = served.repos.snapshot();
    let (_, configured) = repos.list.iter().find(|(name, _)| name == repo).unwrap();
    let id = ItemId::new(format!("{repo}#1"));
    let ctx = Ctx::at(crate::executor::now_ms());
    let claimed = step(&Item::new(id.clone()), &Event::Claim, &ctx).unwrap();
    let linted = step(&claimed.item, &Event::LintFailed, &ctx).unwrap();
    assert_eq!(
        linted.item.state,
        ItemState::NeedsYou(bosun_core::Reason::Lint)
    );
    let at_ms = crate::executor::now_ms();
    served
        .store
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: id,
                name: repo.to_owned(),
                repo: configured.key.clone(),
                card_key: Some("card-1".to_owned()),
                at_ms,
            }),
            Write::Transition {
                stepped: claimed,
                at_ms,
            },
            Write::Transition {
                stepped: linted.clone(),
                at_ms,
            },
        ])
        .await
        .unwrap();
    linted
}

/// The notice of `linted`, queued again by hand under the same key.
async fn queue_again(world: &World, identity: &str, repo: &str, linted: &Stepped) {
    let notice = NewNotice {
        key: format!("needs_you:{}", linted.transition.key),
        event: "needs_you".to_owned(),
        repo: repo.to_owned(),
        item: Some(linted.transition.key.item.to_string()),
        facts: [
            ("reason".to_owned(), "lint".to_owned()),
            ("attempt".to_owned(), linted.transition.attempt.to_string()),
        ]
        .into(),
        at_ms: crate::executor::now_ms(),
    };
    world.state.identities[identity]
        .store
        .writer()
        .write(vec![Write::NoticeQueued(notice)])
        .await
        .unwrap();
}

async fn wait_for(what: &str, limit: Duration, mut done: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// #9: a needs-you item is one message, also when the daemon restarts between the event and
/// the delivery, and when the same notice is queued again under its key before and after it
/// (`mutant_notify_no_dedup_key`: each queue is a row of its own, and two go out).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_needs_you_notification_is_delivered_once_across_a_daemon_restart() {
    const SINK: &str = "notify-outbox-tests-restart";
    let mut world = World::new().await;
    channel(&world, "a", SINK, 1).await;
    let linted = needs_you(&world, "a", "alpha").await;
    queue_again(&world, "a", "alpha", &linted).await;

    // The first send fails: the rows wait for their retry.
    wait_for(
        "the first send to fail",
        Duration::from_secs(10),
        async || {
            world.state.identities["a"]
                .store
                .reader()
                .pending_notices("ops")
                .await
                .unwrap()
                .iter()
                .any(|r| r.tries >= 1)
        },
    )
    .await;
    assert_eq!(bosun_notify::fake::sent(SINK), Vec::<String>::new());

    world.restart().await;
    wait_for("the delivery", Duration::from_secs(10), async || {
        !bosun_notify::fake::sent(SINK).is_empty()
    })
    .await;
    queue_again(&world, "a", "alpha", &linted).await;
    tokio::time::sleep(SETTLE).await;

    let sent = bosun_notify::fake::sent(SINK);
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(
        sent[0].starts_with("bosun a: alpha#1 needs you (lint)"),
        "{sent:#?}"
    );
    assert!(!sent[0].contains("notices"), "one notice: {sent:#?}");
    assert_eq!(
        world.state.identities["a"]
            .store
            .reader()
            .pending_notices("ops")
            .await
            .unwrap(),
        []
    );
    world.close().await;
}

/// #9, #2: a needs-you item of `b` reaches `b`'s channel and never `a`'s, though both are
/// subscribed (`mutant_notify_shared_channel` sends through every identity's channels).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_needs_you_item_of_one_identity_never_reaches_another_identitys_channel() {
    const SINK_A: &str = "notify-outbox-tests-isolation-a";
    const SINK_B: &str = "notify-outbox-tests-isolation-b";
    let world = World::new().await;
    channel(&world, "a", SINK_A, 0).await;
    channel(&world, "b", SINK_B, 0).await;
    needs_you(&world, "b", "beta").await;

    wait_for("b's message", Duration::from_secs(10), async || {
        !bosun_notify::fake::sent(SINK_B).is_empty()
    })
    .await;
    tokio::time::sleep(SETTLE).await;
    let b = bosun_notify::fake::sent(SINK_B);
    assert_eq!(b.len(), 1, "{b:#?}");
    assert!(
        b[0].starts_with("bosun b: beta#1 needs you (lint)"),
        "{b:#?}"
    );
    assert_eq!(bosun_notify::fake::sent(SINK_A), Vec::<String>::new());
    world.close().await;
}

/// Adds the `fake` channel `ops` of `identity` for `needs_you` with no minimum gap, writing to
/// `sink` with the further parameters `params`.
async fn channel_with(world: &World, identity: &str, sink: &str, params: &[(&str, &str)]) {
    channel_gap(world, identity, sink, params, 0).await;
}

/// [`channel_with`], with a minimum gap of `min_gap_s` seconds.
async fn channel_gap(
    world: &World,
    identity: &str,
    sink: &str,
    params: &[(&str, &str)],
    min_gap_s: u64,
) {
    let mut all = serde_json::Map::new();
    all.insert("sink".to_owned(), json!(sink));
    for (key, value) in params {
        all.insert((*key).to_owned(), json!(value));
    }
    world
        .ok(
            "notify.channel.add",
            json!({
                "operator": TOKEN,
                "identity": identity,
                "name": "ops",
                "kind": "fake",
                "params": all,
                "events": ["needs_you"],
                "min_gap_s": min_gap_s,
            }),
        )
        .await;
}

/// Queues a `needs_you` notice of `repo` under `key`, by hand.
async fn queue(world: &World, identity: &str, repo: &str, key: &str) {
    let notice = NewNotice {
        key: key.to_owned(),
        event: "needs_you".to_owned(),
        repo: repo.to_owned(),
        item: Some(format!("{repo}#2")),
        facts: [
            ("reason".to_owned(), "lint".to_owned()),
            ("attempt".to_owned(), "1".to_owned()),
        ]
        .into(),
        at_ms: crate::executor::now_ms(),
    };
    world.state.identities[identity]
        .store
        .writer()
        .write(vec![Write::NoticeQueued(notice)])
        .await
        .unwrap();
}

async fn pending(world: &World, identity: &str) -> Vec<bosun_store::NoticeRow> {
    world.state.identities[identity]
        .store
        .reader()
        .pending_notices("ops")
        .await
        .unwrap()
}

/// #9: a notice delivered while the store refuses its mark is sent once: the drainer writes
/// the mark again at every pass and sends nothing on the channel until it lands, not even a
/// notice queued meanwhile, which goes out after it (`mutant_outbox_send_before_mark_lands`:
/// the delivered notice goes out again at every pass).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_mark_is_retried_and_never_resent() {
    const SINK: &str = "notify-outbox-tests-failed-mark";
    let world = World::new().await;
    channel(&world, "a", SINK, 0).await;
    let faults = world.state.identities["a"].notify.faults().clone();
    faults.refuse_writes.store(true, Ordering::SeqCst);
    needs_you(&world, "a", "alpha").await;

    wait_for("the delivery", Duration::from_secs(10), async || {
        !bosun_notify::fake::sent(SINK).is_empty()
    })
    .await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t1").await;
    tokio::time::sleep(SETTLE).await;
    let sent = bosun_notify::fake::sent(SINK);
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert_eq!(pending(&world, "a").await.len(), 2, "no mark landed");

    faults.refuse_writes.store(false, Ordering::SeqCst);
    wait_for("the outbox to drain", Duration::from_secs(10), async || {
        pending(&world, "a").await.is_empty()
    })
    .await;
    tokio::time::sleep(SETTLE).await;
    let sent = bosun_notify::fake::sent(SINK);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert!(sent[0].contains("alpha#1"), "{sent:#?}");
    assert!(
        sent[1].contains("alpha#2") && !sent[1].contains("alpha#1"),
        "{sent:#?}"
    );
    world.close().await;
}

/// #9: a send refused with the service's own wait (Telegram's `retry_after`) holds the whole
/// channel: a notice queued during the wait is not sent before it ends
/// (`mutant_outbox_hold_only_failed_rows`: it goes out at the next pass).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_holds_every_row_of_the_channel() {
    const SINK: &str = "notify-outbox-tests-retry-after";
    const WAIT: Duration = Duration::from_millis(2_500);
    let world = World::new().await;
    channel_with(
        &world,
        "a",
        SINK,
        &[
            ("fail", "1"),
            ("retry_after_ms", &WAIT.as_millis().to_string()),
        ],
    )
    .await;
    let start = Instant::now();
    needs_you(&world, "a", "alpha").await;
    wait_for(
        "the first send to fail",
        Duration::from_secs(10),
        async || pending(&world, "a").await.iter().any(|r| r.tries >= 1),
    )
    .await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t1").await;

    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        start.elapsed() < WAIT,
        "the test was too slow to see the hold"
    );
    assert_eq!(bosun_notify::fake::sent(SINK), Vec::<String>::new());

    wait_for("the delivery", Duration::from_secs(10), async || {
        pending(&world, "a").await.is_empty()
    })
    .await;
    assert!(start.elapsed() >= WAIT);
    let sent = bosun_notify::fake::sent(SINK);
    assert_eq!(sent.len(), 1, "both notices in one message: {sent:#?}");
    assert!(
        sent[0].contains("alpha#1") && sent[0].contains("alpha#2"),
        "{sent:#?}"
    );
    world.close().await;
}

/// #9: a stop while a send is in flight lets the send end and its mark land, so the message is
/// not sent again at the next start (`mutant_outbox_stop_aborts`: the stop aborts the pass, the
/// message goes out without its mark).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_lets_the_send_in_flight_land_its_mark() {
    const SINK: &str = "notify-outbox-tests-stop";
    let world = World::new().await;
    channel_with(&world, "a", SINK, &[("delay_ms", "1000")]).await;
    needs_you(&world, "a", "alpha").await;
    wait_for("the send to begin", Duration::from_secs(10), async || {
        bosun_notify::fake::sends(SINK) >= 1
    })
    .await;
    assert_eq!(bosun_notify::fake::sent(SINK), Vec::<String>::new());

    world.state.identities["a"].notify.stop().await;
    assert_eq!(bosun_notify::fake::sent(SINK).len(), 1);
    assert_eq!(
        pending(&world, "a").await,
        [],
        "the mark of the delivered notice landed"
    );
    world.close().await;
}

/// #9: a mark the store refused during the pass a stop ends is written once more before the
/// drainer ends, so its notice is not sent again at the next start
/// (`mutant_outbox_stop_drops_pending_marks`: the mark is dropped and the row stays pending).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_tries_the_pending_marks_once_more() {
    const SINK: &str = "notify-outbox-tests-stop-marks";
    let world = World::new().await;
    channel_with(&world, "a", SINK, &[("delay_ms", "1000")]).await;
    // The drainer's first write is the mark of the send: refused; the second is accepted.
    let faults = world.state.identities["a"].notify.faults().clone();
    faults.refuse_next.store(1, Ordering::SeqCst);
    needs_you(&world, "a", "alpha").await;
    wait_for("the send to begin", Duration::from_secs(10), async || {
        bosun_notify::fake::sends(SINK) >= 1
    })
    .await;
    assert_eq!(bosun_notify::fake::sent(SINK), Vec::<String>::new());

    world.state.identities["a"].notify.stop().await;
    assert_eq!(bosun_notify::fake::sent(SINK).len(), 1);
    assert_eq!(
        faults.refuse_next.load(Ordering::SeqCst),
        0,
        "the first mark was refused"
    );
    assert_eq!(
        pending(&world, "a").await,
        [],
        "the refused mark landed at the stop"
    );
    world.close().await;
}

/// #246: a mark the store refuses at the send and again at the stop is logged before its last
/// try, with its notices' ids, and logged again once that try is refused, each line with
/// `warning:` first: the daemon aborts the drainer after its stop deadline, so the first line
/// is said whatever the tries do. The row stays pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mark_refused_twice_is_logged_at_stop() {
    const SINK: &str = "notify-outbox-tests-stop-marks-logged";
    let world = World::new().await;
    channel_with(&world, "a", SINK, &[("delay_ms", "1000")]).await;
    // The drainer's first write is the mark of the send, its second the try at the stop: both
    // refused.
    let faults = world.state.identities["a"].notify.faults().clone();
    faults.refuse_next.store(2, Ordering::SeqCst);
    needs_you(&world, "a", "alpha").await;
    wait_for("the send to begin", Duration::from_secs(10), async || {
        bosun_notify::fake::sends(SINK) >= 1
    })
    .await;

    world.state.identities["a"].notify.stop().await;
    assert_eq!(bosun_notify::fake::sent(SINK).len(), 1);
    assert_eq!(faults.refuse_next.load(Ordering::SeqCst), 0, "both refused");
    let rows = pending(&world, "a").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let ids = format!("{:?}", [rows[0].id]);
    let lines = faults.lines.lock().unwrap().clone();
    let warned = |what: &str| {
        lines
            .iter()
            .filter(|l| l.starts_with("warning: ") && l.contains(&ids) && l.contains(what))
            .count()
    };
    assert_eq!(warned("is pending at the stop"), 1, "{lines:#?}");
    assert_eq!(warned("is lost at the stop"), 1, "{lines:#?}");
    let pending_at = lines
        .iter()
        .position(|l| l.contains("is pending at the stop"));
    let lost_at = lines.iter().position(|l| l.contains("is lost at the stop"));
    assert!(pending_at < lost_at, "{lines:#?}");
    world.close().await;
}

/// #9, #208: notices queued within a channel's minimum gap after a message go out as one
/// message once the gap has passed, through the drainer (`mutant_outbox_gap_ignored`: the
/// drainer passes no gap, and each goes out at its own pass).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_within_the_gap_is_sent_as_one_message_after_it() {
    const SINK: &str = "notify-outbox-tests-burst";
    let world = World::new().await;
    channel_gap(&world, "a", SINK, &[], 2).await;
    // The channel never sent: the first notice goes out at once.
    queue(&world, "a", "alpha", "needs_you:alpha#2/t1").await;
    wait_for("the first message", Duration::from_secs(10), async || {
        bosun_notify::fake::sent(SINK).len() == 1
    })
    .await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t2").await;
    // At least four polls of the drainer, still within the gap.
    tokio::time::sleep(Duration::from_millis(300)).await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t3").await;

    wait_for("the second message", Duration::from_secs(10), async || {
        bosun_notify::fake::sent(SINK).len() >= 2
    })
    .await;
    tokio::time::sleep(SETTLE).await;
    let sent = bosun_notify::fake::sent(SINK);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert!(sent[1].starts_with("bosun a: 2 notices"), "{sent:#?}");
    world.close().await;
}

/// One request a [`receiver`] got: its headers, lowercased by name, and its raw body.
struct Received {
    headers: std::collections::BTreeMap<String, String>,
    body: Vec<u8>,
}

/// A webhook receiver on a local port that answers 204 to `count` requests, the first only
/// once `go` says so; each request goes to the returned receiver.
fn receiver(
    count: usize,
    go: std::sync::mpsc::Receiver<()>,
) -> (u16, std::sync::mpsc::Receiver<Received>) {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for n in 0..count {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = std::collections::BTreeMap::new();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                }
            }
            let length = headers
                .get("content-length")
                .map_or(0, |l: &String| l.parse().unwrap());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            if n == 0 {
                let _ = go.recv_timeout(Duration::from_secs(10));
            }
            let mut stream = stream;
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
            let _ = tx.send(Received { headers, body });
        }
    });
    (port, rx)
}

/// #9: a `webhook` channel gets each notice of the outbox as its own signed request, under the
/// delivery id of its row (`mutant_outbox_webhook_text_only`: the drainer sends the coalesced
/// text, one request of kind `test`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_webhook_channel_gets_one_signed_post_per_notice() {
    const SECRET: &str = "synthetic-webhook-secret-7d2e";
    let world = World::new().await;
    let (go, wait) = std::sync::mpsc::channel();
    let (port, rx) = receiver(2, wait);
    world
        .ok(
            "notify.channel.add",
            json!({
                "operator": TOKEN,
                "identity": "a",
                "name": "ops",
                "kind": "webhook",
                "params": {"url": format!("http://127.0.0.1:{port}/hook")},
                "events": ["needs_you"],
                "min_gap_s": 0,
                "secret": SECRET,
            }),
        )
        .await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t1").await;
    queue(&world, "a", "alpha", "needs_you:alpha#2/t2").await;
    // The first request waits for its answer, so neither row is marked yet.
    let mut ids: Vec<String> = pending(&world, "a")
        .await
        .iter()
        .map(|r| format!("a-{}", r.id))
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    go.send(()).unwrap();

    let mut got = Vec::new();
    wait_for("two requests", Duration::from_secs(10), async || {
        got.extend(rx.try_iter());
        got.len() >= 2
    })
    .await;
    let mut deliveries = Vec::new();
    for request in &got {
        assert_eq!(request.headers["x-bosun-event"], "needs_you");
        assert_eq!(
            request.headers["x-bosun-signature-256"],
            bosun_notify::webhook::sign(SECRET.as_bytes(), &request.body)
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["identity"], "a", "{body}");
        assert_eq!(body["repository"], "alpha", "{body}");
        deliveries.push(request.headers["x-bosun-delivery"].clone());
    }
    assert_ne!(deliveries[0], deliveries[1]);
    deliveries.sort();
    ids.sort();
    assert_eq!(deliveries, ids);
    wait_for("the outbox to drain", Duration::from_secs(10), async || {
        pending(&world, "a").await.is_empty()
    })
    .await;
    world.close().await;
}
