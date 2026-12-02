//! Synthetic Bot API and identity databases. Every HTTP request is on a private loopback port.

use std::sync::atomic::Ordering;
use std::time::Instant;

use bosun_core::ItemId;
use bosun_store::{NewItem, Write};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::notify_tests::{TOKEN, World};

const BOT_ID: i64 = 812_345_671;
const CHAT: i64 = 101;
const SENDER: i64 = 102;
const DEADLINE: Duration = Duration::from_secs(10);

fn token() -> String {
    format!("{BOT_ID}:{}", "a".repeat(35))
}

fn config() -> TelegramBot {
    TelegramBot {
        identity: "a".to_owned(),
        channel: "private-chat".to_owned(),
        chat_id: CHAT,
        sender_id: SENDER,
    }
}

async fn add_channel(world: &World) {
    world
        .ok(
            "notify.channel.add",
            json!({
                "operator": TOKEN, "identity": "a", "name": "private-chat", "kind": "telegram",
                "params": {"chat": CHAT.to_string()}, "secret": token(),
                "events": ["needs_you"], "min_gap_s": 60,
            }),
        )
        .await;
}

struct FakeApi(TcpListener);

impl FakeApi {
    async fn new() -> Self {
        Self(TcpListener::bind(("127.0.0.1", 0)).await.unwrap())
    }

    async fn launch(&self, world: &World, config: Option<&TelegramBot>) -> Option<Running> {
        let port = self.0.local_addr().unwrap().port();
        launch(&world.state, config, world.dir.path(), |row, secret| {
            Telegram::loopback_for_test(port, &row.params, Some(secret))
        })
        .await
    }

    async fn request(&self, method: &str) -> Request {
        let (stream, body, line) = tokio::time::timeout(DEADLINE, async {
            let mut io = BufReader::new(self.0.accept().await.unwrap().0);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let mut length = None;
            loop {
                let mut header = String::new();
                assert!(io.read_line(&mut header).await.unwrap() > 0);
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            io.read_exact(&mut body).await.unwrap();
            (
                io.into_inner(),
                serde_json::from_slice::<Value>(&body).unwrap(),
                line,
            )
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {method}"));
        let path = line.split_whitespace().nth(1).unwrap();
        assert_eq!(path.rsplit('/').next(), Some(method), "{body}");
        assert_eq!(path, format!("/bot{}/{method}", token()));
        Request { stream, body }
    }

    async fn poll(&self, offset: i64) -> Request {
        let request = self.request("getUpdates").await;
        assert_eq!(
            request.body,
            json!({"offset": offset, "limit": 32, "timeout": 20, "allowed_updates": ["message"]}),
        );
        request
    }

    async fn quiet(&self) {
        assert!(
            tokio::time::timeout(Duration::from_millis(350), self.0.accept())
                .await
                .is_err(),
            "an unexpected Telegram request arrived"
        );
    }

    async fn reply(&self, expected: &str) {
        let reply = self.request("sendMessage").await;
        reply.assert_text(expected);
        reply.send(200, json!({"ok": true})).await;
    }
}

struct Request {
    stream: TcpStream,
    body: Value,
}

impl Request {
    fn assert_text(&self, text: &str) {
        assert_eq!(
            self.body,
            json!({"chat_id": CHAT, "text": text, "link_preview_options": {"is_disabled": true}}),
        );
    }

    async fn send(mut self, status: u16, body: Value) {
        let body = body.to_string();
        let wire = format!(
            "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        self.stream.write_all(wire.as_bytes()).await.unwrap();
    }

    async fn updates(self, updates: Vec<Value>) {
        self.send(200, json!({"ok": true, "result": updates})).await;
    }

    async fn stop(self, bot: Running) {
        bot.stop.send(true).unwrap();
        self.updates(Vec::new()).await;
        bot.stop().await;
    }
}

fn message(id: i64, text: &str) -> Value {
    json!({
        "update_id": id,
        "message": {
            "chat": {"id": CHAT, "type": "private"}, "from": {"id": SENDER},
            "date": now_s(), "text": text,
        }
    })
}

#[tokio::test]
async fn telegram_bot_requires_private_allowlisted_identity() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let mut group = message(1, "/status");
    group["message"]["chat"]["type"] = json!("group");
    let mut foreign_sender = message(2, "/status");
    foreign_sender["message"]["from"]["id"] = json!(SENDER + 1);
    let mut foreign_chat = message(3, "/status");
    foreign_chat["message"]["chat"]["id"] = json!(CHAT + 1);
    let edited = json!({"update_id": 4, "edited_message": message(4, "/status")["message"]});
    let mut old = message(6, "/status");
    old["message"]["date"] = json!(now_s() - MAX_AGE_S - 10);
    let mut missing_sender = message(7, "/status");
    missing_sender["message"]
        .as_object_mut()
        .unwrap()
        .remove("from");
    let mut other_bot = message(8, "/status");
    other_bot["message"]["from"]["is_bot"] = json!(true);
    api.poll(-32)
        .await
        .updates(vec![
            group,
            foreign_sender,
            foreign_chat,
            edited,
            message(5, "/restart"),
            old,
            missing_sender,
            other_bot,
        ])
        .await;
    let next = api.poll(9).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    next.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_bot_is_opt_in_and_has_one_local_poller_per_bot() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    assert!(api.launch(&world, None).await.is_none());
    let mut mismatch = config();
    mismatch.chat_id += 1;
    assert!(api.launch(&world, Some(&mismatch)).await.is_none());
    api.quiet().await;

    let first = api.launch(&world, Some(&config())).await.unwrap();
    let request = api.poll(-32).await;
    assert!(api.launch(&world, Some(&config())).await.is_none());
    api.quiet().await;
    request.stop(first).await;
    let second = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32).await.stop(second).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_bot_restart_deduplicates_updates() {
    let mut world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let update = message(40, "/status");
    api.poll(-32)
        .await
        .updates(vec![update.clone(), update.clone()])
        .await;
    api.reply("Status: 0 recorded items").await;
    let pending = api.poll(41).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 1);
    pending.stop(bot).await;

    world.restart().await;
    // The test credential store is in memory, so rehydrate the same channel fixture.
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
    let resumed = api.request("getUpdates").await;
    let offset = resumed.body["offset"].clone();
    // Replay despite the offset to check that the local copy rejects the update too.
    resumed.updates(vec![message(41, "/help"), update]).await;
    api.reply("/help /queue /status /tokens").await;
    assert_eq!(
        offset, 41,
        "the first request after restart must acknowledge update 40"
    );
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    api.poll(42).await.stop(bot).await;
    assert_eq!(served.store.reader().item_counts().await.unwrap(), []);
    world.close().await;
}

async fn record_item(world: &World, identity: &str, repo: &str, card: u64) {
    let served = &world.state.identities[identity];
    served
        .store
        .writer()
        .write(vec![Write::Item(NewItem {
            item: ItemId(format!("{repo}#{card}")),
            name: repo.to_owned(),
            repo: served.repos.snapshot().list[0].1.key.clone(),
            card_key: Some(card.to_string()),
            at_ms: crate::overview::now_ms(),
        })])
        .await
        .unwrap();
}

#[tokio::test]
async fn telegram_bot_reports_only_one_identitys_read_only_numbers() {
    let world = World::with_boards(&[
        ("a", &[("alpha", Some(false))]),
        ("b", &[("beta", Some(false))]),
    ])
    .await;
    std::fs::write(
        world.dir.path().join("alpha-board.toml"),
        "[[card]]\nid = 1\ncolumn = 'Ready'\ntitle = 'PRIVATE CARD TITLE'\nbody = 'PRIVATE CARD BODY'\n",
    ).unwrap();
    record_item(&world, "a", "alpha", 1).await;
    record_item(&world, "b", "beta", 2).await;
    record_item(&world, "b", "beta", 3).await;
    let usage = |id, input| crate::view_tests::message(id, "private-session", 1_000, input, 17);
    world.state.identities["b"]
        .store
        .writer()
        .write(usage(1, 9_999))
        .await
        .unwrap();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/tokens")])
        .await;
    api.reply("Usage unavailable (no recorded messages).").await;

    world.state.identities["a"]
        .store
        .writer()
        .write(usage(2, 321))
        .await
        .unwrap();
    api.poll(2)
        .await
        .updates(vec![
            message(2, "/help"),
            message(3, "/queue"),
            message(4, "/status"),
            message(5, "/tokens"),
        ])
        .await;
    api.reply("/help /queue /status /tokens").await;
    api.reply(
        "Queue: 1 repositories\nalpha: Backlog 0 Ready 1 In progress 0 Verify 0 Done 0 Needs you 0",
    )
    .await;
    api.reply("Status: 1 recorded items\nready: 1").await;
    api.reply("Recorded usage: 1 messages\nInput: 321\nOutput: 0\nCache read: 17\nCache write (5m): 0\nCache write (1h): 0").await;
    api.poll(6).await.stop(bot).await;
    assert_eq!(
        world.state.identities["a"]
            .store
            .reader()
            .item_counts()
            .await
            .unwrap(),
        [("ready".to_owned(), 1)]
    );
    world.close().await;
}

#[tokio::test]
async fn telegram_bot_honors_poll_and_reply_rate_limits_without_repeating_queries() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let limited = json!({"ok": false, "error_code": 429, "parameters": {"retry_after": 1}});
    let poll = api.poll(-32).await;
    let at = Instant::now();
    poll.send(429, limited.clone()).await;
    let next = api.poll(-32).await;
    assert!(at.elapsed() >= Duration::from_secs(1));
    next.updates(vec![message(5, "/status")]).await;
    let reply = api.request("sendMessage").await;
    let at = Instant::now();
    reply.send(429, limited).await;
    api.reply("Status: 0 recorded items").await;
    assert!(at.elapsed() >= Duration::from_secs(1));
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 1);
    api.poll(6).await.stop(bot).await;
    assert_eq!(
        world.state.identities["a"]
            .store
            .reader()
            .item_counts()
            .await
            .unwrap(),
        [],
    );
    world.close().await;
}

#[tokio::test]
async fn telegram_bot_backs_off_conflicts_and_never_retries_an_ambiguous_send() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let poll = api.poll(-32).await;
    let at = Instant::now();
    poll.send(409, json!({"ok": false, "error_code": 409}))
        .await;
    let retry = api.poll(-32).await;
    assert!(at.elapsed() >= INITIAL_BACKOFF);
    retry.updates(vec![message(10, "/help")]).await;
    let reply = api.request("sendMessage").await;
    // Telegram may have accepted the reply before the response was lost.
    drop(reply);
    api.poll(11).await.stop(bot).await;
    world.close().await;
}
