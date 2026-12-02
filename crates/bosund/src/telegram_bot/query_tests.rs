//! Read-only board and status commands through the loopback Bot API.

use bosun_core::{Ctx, Event, Item, LimitSample, step};
use bosun_store::{CardActor, CardColumn, CardOrigin, LimitWindow, NewCard, WindowSource};

use super::*;

fn card(id: u64, repo: &str, column: CardColumn, title: &str) -> Write {
    Write::CardCreated(NewCard {
        id: Some(id),
        key: format!("fixture-{id}"),
        repo: repo.to_owned(),
        title: title.to_owned(),
        body: "private body and verdict output from /synthetic/work".to_owned(),
        column,
        labels: vec!["private-tool-output".to_owned()],
        origin: CardOrigin::User,
        origin_key: None,
        actor: CardActor::User,
        at_ms: 1,
    })
}

async fn seed(world: &World, identity: &str, cards: Vec<Write>) {
    world.state.identities[identity]
        .store
        .writer()
        .write(cards)
        .await
        .unwrap();
}

#[tokio::test]
async fn telegram_follow_query_uses_configured_identity() {
    let world = World::with(&[("a", &["alpha", "alpine"]), ("b", &["beta"])]).await;
    seed(
        &world,
        "a",
        vec![
            card(1, "alpha", CardColumn::Ready, "Local Ready"),
            card(2, "alpha", CardColumn::NeedsYou, "Local Attention"),
            card(3, "alpine", CardColumn::Ready, "Another local repository"),
            card(4, "alpha", CardColumn::Ready, "An archived card"),
            Write::CardArchived {
                card: 4,
                archived: true,
                actor: CardActor::User,
                at_ms: 2,
            },
        ],
    )
    .await;
    seed(
        &world,
        "b",
        vec![
            card(1, "beta", CardColumn::Done, "Foreign card with the same ID"),
            card(9, "beta", CardColumn::NeedsYou, "Foreign Attention"),
        ],
    )
    .await;
    record_item(&world, "a", "alpha", 2).await;
    let now = crate::overview::now_ms();
    let mut item = Item::new(ItemId::new("alpha#2"));
    for event in [
        Event::Claim,
        Event::ClaimConfirmed,
        Event::Question { attempt: 1 },
    ] {
        let stepped = step(&item, &event, &Ctx::at(now)).unwrap();
        item = stepped.item.clone();
        seed(
            &world,
            "a",
            vec![Write::Transition {
                stepped,
                at_ms: now,
            }],
        )
        .await;
    }
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();

    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/card C-1"),
            message(2, "/card c-2 alpha"),
            message(3, "/card C-9"),
            message(4, "/card C-1 alpine"),
            message(5, "/attention"),
            message(6, "/attention alpine"),
            message(7, "/queue alpha"),
            message(8, "/queue"),
            message(9, "/queue beta"),
            message(10, "/card C-4 alpha"),
        ])
        .await;
    for expected in [
        "C-1 — Ready · waiting for the scheduler",
        "C-2 — Needs you · attempt 1 (spawned) · question",
        "Card C-9 was not found.",
        "Card C-1 was not found.",
        "Attention: 1 card\nC-2 — Needs you · attempt 1 (spawned) · question",
        "Attention: 0 cards",
        "Ready: 1 card\nC-1 — Ready · waiting for the scheduler",
        concat!(
            "Queue: 2 repositories\nalpha: unavailable\nalpine: unavailable\n\n",
            "Ready: 2 cards\nC-1 — Ready · waiting for the scheduler\nC-3 — Ready · waiting for the scheduler",
        ),
        "Unknown repository. Use its exact configured name or check /queue.",
        "C-4 — Ready (archived)",
    ] {
        api.reply(expected).await;
    }
    api.poll(11).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_query_titles_require_the_reporting_opt_in() {
    let world = World::with(&[("a", &["alpha", "alpine"]), ("b", &["beta"])]).await;
    seed(
        &world,
        "a",
        (21..=29)
            .map(|id| {
                card(
                    id,
                    "alpine",
                    CardColumn::Ready,
                    "Earlier but outside the filter",
                )
            })
            .collect(),
    )
    .await;
    let secret = format!("sk-{}", "A".repeat(32));
    let first_title = format!("First title {secret}\n{}", "🧭".repeat(100));
    let long_title = "🧭".repeat(300);
    let mut cards = vec![
        card(1, "alpha", CardColumn::Ready, &first_title),
        card(
            2,
            "alpha",
            CardColumn::Ready,
            r"Path C:\synthetic workspace\draft.txt",
        ),
        card(3, "alpha", CardColumn::NeedsYou, "Attention title"),
    ];
    cards.extend((4..=15).map(|id| card(id, "alpha", CardColumn::Ready, &long_title)));
    seed(&world, "a", cards).await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let drafts_only = TelegramBot {
        draft_enabled: true,
        draft_include_titles: true,
        ..config()
    };
    let bot = api.launch(&world, Some(&drafts_only)).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/card C-1"),
            message(2, "/queue alpha"),
            message(3, "/attention alpha"),
        ])
        .await;
    api.reply("C-1 — Ready · waiting for the scheduler").await;
    let no_titles = [1, 2, 4, 5, 6, 7, 8, 9]
        .map(|id| format!("C-{id} — Ready · waiting for the scheduler"))
        .join("\n");
    api.reply(&format!(
        "Ready: 14 cards\n{no_titles}\nShowing 8 of 14 cards."
    ))
    .await;
    api.reply("Attention: 1 card\nC-3 — Needs you · review on the board")
        .await;
    api.poll(4).await.stop(bot).await;

    let reports_only = TelegramBot {
        report_include_titles: true,
        ..config()
    };
    let bot = api.launch(&world, Some(&reports_only)).await.unwrap();
    api.poll(4)
        .await
        .updates(vec![
            message(4, "/card C-1"),
            message(5, "/card C-2"),
            message(6, "/attention alpha"),
            message(7, "/queue alpha"),
        ])
        .await;
    let first = format!(
        "C-1 — Ready · waiting for the scheduler — First title [redacted] {}…",
        "🧭".repeat(57),
    );
    let second = "C-2 — Ready · waiting for the scheduler — [title omitted]";
    api.reply(&first).await;
    api.reply(second).await;
    api.reply("Attention: 1 card\nC-3 — Needs you · review on the board — Attention title")
        .await;

    let reply = api.request("sendMessage").await;
    let text = reply.body["text"].as_str().unwrap();
    assert!(text.encode_utf16().count() <= 4_096);
    let capped = format!("{}…", "🧭".repeat(80));
    let capped_lines = (4..=9)
        .map(|id| format!("C-{id} — Ready · waiting for the scheduler — {capped}"))
        .collect::<Vec<_>>()
        .join("\n");
    reply.assert_text(&format!(
        "Ready: 14 cards\n{first}\n{second}\n{capped_lines}\nShowing 8 of 14 cards."
    ));
    reply.send(200, json!({"ok": true})).await;
    api.poll(8).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_query_bounds_legacy_queue_replies_and_outstanding_reads() {
    use std::sync::Mutex;
    use std::sync::mpsc;

    use crate::executor::board::Lazy;

    let world = World::with_boards(&[("a", &[("alpha", Some(false))])]).await;
    let repos = &world.state.identities["a"].repos;
    let snapshot = repos.snapshot();
    let mut board = snapshot.boards["alpha"].as_ref().unwrap().clone();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = requests.clone();
    board.queue = Arc::new(Lazy::new(Box::new(move || {
        started.fetch_add(1, Ordering::SeqCst);
        let _ = wait.lock().unwrap().recv_timeout(DEADLINE);
        Err(bosun_queue::QueueError::Setup(
            "synthetic unavailable board".into(),
        ))
    })));
    repos.insert("alpha", snapshot.list[0].1.clone(), Ok(board));
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/queue"), message(2, "/queue")])
        .await;
    for _ in 0..2 {
        api.reply("Queue: 1 repositories\nalpha: unavailable").await;
    }
    let pending = api.poll(3).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    pending.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_query_validates_before_reading_and_keeps_ingress_checks() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let mut foreign = message(1, "/attention alpha");
    foreign["message"]["from"]["id"] = json!(SENDER + 1);
    let mut stale = message(2, "/queue alpha");
    stale["message"]["date"] = json!(now_s() - MAX_AGE_S - 1);
    let help = message(3, "/help");
    api.poll(-32)
        .await
        .updates(vec![
            foreign,
            stale,
            help,
            message(3, "/card C-1"),
            message(4, "/card"),
            message(5, "/card C-9223372036854775808"),
            message(6, "/card C-0"),
            message(7, "/card C-1 alpha extra"),
            message(8, "/card C-+1"),
            message(9, "/queue alpha extra"),
            message(10, "/attention alpha extra"),
        ])
        .await;
    api.reply("/help /status /tokens\n/chart 1h or /chart 24h\n/card C-ID [repo]\n/attention [repo]\n/queue [repo]").await;
    for _ in 0..5 {
        api.reply("Usage: /card C-ID [repo] (for example, /card C-12).")
            .await;
    }
    api.reply("Usage: /queue [repo].").await;
    api.reply("Usage: /attention [repo].").await;
    let pending = api.poll(11).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    pending
        .updates(vec![message(11, "/queue Alpha"), message(12, "/queue")])
        .await;
    api.reply("Unknown repository. Use its exact configured name or check /queue.")
        .await;
    api.reply("Queue: 1 repositories\nalpha: unavailable").await;
    api.poll(13).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_query_status_reports_observed_limits_and_freshness() {
    let world = World::new().await;
    let now = crate::overview::now_ms();
    let observed = |bucket: &str, window_minutes, used_bp, observed_ms, reset_ms| {
        Write::LimitSample(LimitSample {
            provider: "codex".to_owned(),
            bucket: bucket.to_owned(),
            window_minutes,
            used_bp,
            observed_ms,
            reset_ms,
        })
    };
    seed(
        &world,
        "a",
        vec![
            observed(
                "private-bucket",
                300,
                2575,
                now - 90_000,
                Some(now + 3_600_000),
            ),
            observed("private-bucket", 1, 9900, now - 150_000, None),
            Write::LimitWindow(LimitWindow {
                provider: "claude".to_owned(),
                kind: "private-window".to_owned(),
                start_ms: now - 210_000,
                reset_ms: now + 3_600_000,
                source: WindowSource::Reported,
            }),
        ],
    )
    .await;
    seed(
        &world,
        "b",
        vec![observed("foreign-bucket", 30, 7777, now, None)],
    )
    .await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/status")])
        .await;
    api.reply(
        "Status: 0 recorded items\nCodex observed limits:\n  1m window: 99.00% used · stale, observed 2m ago\n  \
         300m window: 25.75% used · current window, observed 1m ago\nClaude observed limits:\n  \
         Limit reached · current window, observed 3m ago",
    ).await;
    api.poll(2).await.stop(bot).await;
    world.close().await;
}
