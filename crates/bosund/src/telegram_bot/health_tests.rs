//! Health observations come from the command worker's own loopback Bot API.

use bosun_api::rpc::code;
use bosun_api::{Method, TelegramHealth, TelegramHealthError, TelegramWorkerState, method};

use super::*;
use crate::overview::now_ms;

const METHOD: &str = method::NotifyTelegramHealth::NAME;

async fn read(world: &World, identity: &str) -> TelegramHealth {
    let result = world.ok(METHOD, json!({ "identity": identity })).await;
    serde_json::from_value(result).expect("RPC health has only the typed status fields")
}

fn initial_health(world: &World, state: TelegramWorkerState) -> TelegramHealth {
    TelegramHealth {
        daemon_started_ms: world.state.started_ms,
        state,
        ..TelegramHealth::default()
    }
}

async fn wait_for(world: &World, observed: impl Fn(&TelegramHealth) -> bool) -> TelegramHealth {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let health = read(world, "a").await;
            if observed(&health) {
                return health;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker did not publish the failure")
}

#[tokio::test]
async fn telegram_follow_health_distinguishes_polling_from_reply_delivery() {
    let mut world = World::new().await;
    world.state.started_ms = now_ms();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();

    let first_poll = api.poll(-32).await;
    assert_eq!(
        read(&world, "a").await,
        initial_health(&world, TelegramWorkerState::Starting)
    );
    let before_poll = now_ms();
    first_poll.updates(Vec::new()).await;
    let poll = api.request("getUpdates").await;
    assert!(poll.body.get("offset").is_none());
    let empty = read(&world, "a").await;
    assert_eq!(empty.state, TelegramWorkerState::Healthy);
    assert!((before_poll..=now_ms()).contains(&empty.last_poll_ok_ms.unwrap()));
    assert_eq!(empty.last_reply_ok_ms, None);
    assert_eq!(empty.reply_successes, 0);
    assert_eq!(empty.reply_failures, 0);
    assert_eq!(empty.last_error, None);

    poll.updates(vec![message(40, "/help")]).await;
    let reply = api.request("sendMessage").await;
    reply.assert_text(HELP);
    let store = world.state.identities["a"].store.reader();
    assert_eq!(store.telegram_cursor(BOT_ID).await.unwrap().unwrap().0, 40);
    let pending = read(&world, "a").await;
    assert_eq!(
        pending.last_reply_ok_ms, None,
        "the update was only acknowledged"
    );
    assert_eq!(pending.reply_successes, 0);
    assert_eq!(pending.reply_failures, 0);
    reply
        .send(
            403,
            json!({"ok": false, "description": "synthetic failure"}),
        )
        .await;
    let poll = api.poll(41).await;
    let failed = read(&world, "a").await;
    assert_eq!(failed.state, TelegramWorkerState::Healthy);
    assert_eq!(failed.last_reply_ok_ms, None);
    assert_eq!(failed.reply_successes, 0);
    assert_eq!(failed.reply_failures, 1);
    assert_eq!(failed.last_error, Some(TelegramHealthError::Rejected));

    poll.updates(vec![message(41, "/help")]).await;
    let reply = api.request("sendMessage").await;
    reply.assert_text(HELP);
    reply
        .send(429, json!({"ok": false, "parameters": {"retry_after": 1}}))
        .await;
    let throttled = wait_for(&world, |health| {
        health.last_error == Some(TelegramHealthError::RateLimited)
    })
    .await;
    assert_eq!(throttled.state, TelegramWorkerState::Backoff);
    assert_eq!(throttled.reply_successes, 0);
    assert_eq!(throttled.reply_failures, 2);
    assert_eq!(throttled.rate_limits, 1);
    assert_eq!(throttled.last_reply_ok_ms, None);
    let retry = api.request("sendMessage").await;
    retry.assert_text(HELP);
    let before_reply = now_ms();
    retry.send(200, json!({"ok": true})).await;
    let poll = api.poll(42).await;
    let delivered = read(&world, "a").await;
    assert_eq!(delivered.state, TelegramWorkerState::Healthy);
    assert_eq!(delivered.reply_successes, 1);
    assert_eq!(delivered.reply_failures, 2);
    assert!((before_reply..=now_ms()).contains(&delivered.last_reply_ok_ms.unwrap()));

    assert_poll_failures(&world, &api, poll, delivered).await;
    let outbox = world
        .ok("notify.channel.status", json!({"identity": "a"}))
        .await;
    for count in ["pending", "sent", "dropped"] {
        assert_eq!(outbox["channels"][0][count], 0);
    }
    api.quiet().await;
    bot.stop().await;
    world.close().await;
}

async fn assert_poll_failures(
    world: &World,
    api: &FakeApi,
    poll: Request,
    delivered: TelegramHealth,
) {
    poll.send(429, json!({"ok": false, "parameters": {"retry_after": 1}}))
        .await;
    let throttled = wait_for(world, |health| health.rate_limits == 2).await;
    assert_eq!(
        throttled,
        TelegramHealth {
            state: TelegramWorkerState::Backoff,
            rate_limits: 2,
            last_error: Some(TelegramHealthError::RateLimited),
            ..delivered
        }
    );
    api.poll(42).await.send(409, json!({"ok": false})).await;
    let conflict = wait_for(world, |health| {
        health.last_error == Some(TelegramHealthError::Conflict)
    })
    .await;
    assert_eq!(
        conflict,
        TelegramHealth {
            last_error: Some(TelegramHealthError::Conflict),
            ..throttled
        }
    );
}

#[tokio::test]
async fn telegram_follow_health_is_scoped_and_sanitized() {
    let mut world = World::new().await;
    world.state.started_ms = now_ms();
    let api = FakeApi::new().await;
    let disabled = initial_health(&world, TelegramWorkerState::Disabled);
    assert_eq!(read(&world, "a").await, disabled);
    let unknown = world
        .call(METHOD, json!({"identity": "unknown"}))
        .await
        .unwrap_err();
    assert_eq!(unknown["code"], code::UNKNOWN_IDENTITY);

    assert!(api.launch(&world, Some(&config())).await.is_none());
    let unavailable = read(&world, "a").await;
    assert_eq!(unavailable.state, TelegramWorkerState::Unavailable);
    assert_eq!(unavailable.last_error, Some(TelegramHealthError::Startup));
    api.quiet().await;
    add_channel(&world).await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(57, "/help")])
        .await;
    let row = channel(world.state.identities["a"].store.reader(), "private-chat")
        .await
        .unwrap()
        .unwrap();
    let raw = format!(
        "synthetic failure /bot{}/sendMessage {:?} chat={CHAT} user={SENDER} text={HELP}",
        token(),
        row.secret_entry,
    );
    api.request("sendMessage")
        .await
        .send(403, json!({"ok": false, "description": raw}))
        .await;
    let pending = api.poll(58).await;
    let result = world.ok(METHOD, json!({"identity": "a"})).await;
    let serialized = result.to_string();
    for forbidden in [
        "private-chat",
        &row.secret_entry,
        &token(),
        "sendMessage",
        "synthetic failure",
        "chat=",
        "user=",
        "text=",
        "/help",
    ] {
        assert!(!serialized.contains(forbidden), "RPC exposed {forbidden}");
    }
    let observed: TelegramHealth = serde_json::from_value(result).unwrap();
    assert_eq!(observed.state, TelegramWorkerState::Healthy);
    assert_eq!(observed.last_error, Some(TelegramHealthError::Rejected));
    assert_eq!(observed.reply_failures, 1);
    assert_eq!(read(&world, "b").await, disabled);
    api.quiet().await;

    world
        .ok(
            "notify.channel.remove",
            json!({"operator": TOKEN, "identity": "a", "name": "private-chat"}),
        )
        .await;
    add_channel(&world).await;
    // The original poll is still outstanding. The read already sees the new channel row.
    assert_eq!(
        read(&world, "a").await,
        TelegramHealth {
            state: TelegramWorkerState::Unavailable,
            last_error: Some(TelegramHealthError::ChannelUnavailable),
            ..observed
        }
    );
    pending.updates(Vec::new()).await;
    tokio::time::timeout(DEADLINE, bot.task)
        .await
        .unwrap()
        .unwrap();
    api.quiet().await;

    world.restart().await;
    world.state.started_ms = now_ms();
    let served = &world.state.identities["a"];
    let row = channel(served.store.reader(), "private-chat")
        .await
        .unwrap()
        .unwrap();
    served
        .notify
        .secrets()
        .put(&row.secret_entry, &token())
        .unwrap();
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let first = api.poll(58).await;
    assert_eq!(
        read(&world, "a").await,
        initial_health(&world, TelegramWorkerState::Starting)
    );
    first.stop(bot).await;
    world.close().await;
}
