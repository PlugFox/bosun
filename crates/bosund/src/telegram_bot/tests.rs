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

#[path = "chart_tests.rs"]
mod chart_tests;
#[path = "delivery_report_tests.rs"]
mod delivery_report_tests;
#[path = "draft_tests.rs"]
mod draft_tests;
#[path = "health_tests.rs"]
mod health_tests;
#[path = "menu_tests.rs"]
mod menu_tests;
#[path = "query_tests.rs"]
mod query_tests;

const BOT_ID: i64 = 812_345_671;
const CHAT: i64 = 101;
const SENDER: i64 = 102;
const DEADLINE: Duration = Duration::from_secs(10);
const NO_OBSERVATIONS: &str = "\nCodex observed limits unavailable (no observations).\n\
    Claude observed limits unavailable (no recent observations).";

fn token() -> String {
    format!("{BOT_ID}:{}", "a".repeat(35))
}

fn config() -> TelegramBot {
    TelegramBot {
        identity: "a".to_owned(),
        channel: "private-chat".to_owned(),
        access: TelegramAccess::Legacy {
            chat_id: CHAT,
            sender_id: SENDER,
        },
        report_include_titles: false,
        draft_enabled: false,
        draft_planner: TelegramDraftPlanner::Disabled,
        draft_include_titles: false,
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
        self.launch_with_planner(world, config, None).await
    }

    async fn launch_with_planner(
        &self,
        world: &World,
        config: Option<&TelegramBot>,
        planner: Option<Box<dyn draft::Planner>>,
    ) -> Option<Running> {
        self.launch_with_menus(world, config, planner, menu::Menus::default())
            .await
    }

    async fn launch_with_menus(
        &self,
        world: &World,
        config: Option<&TelegramBot>,
        planner: Option<Box<dyn draft::Planner>>,
        menus: menu::Menus,
    ) -> Option<Running> {
        let port = self.0.local_addr().unwrap().port();
        launch(
            &world.state,
            config,
            world.dir.path(),
            |row, secret| Telegram::loopback_for_test(port, &row.params, Some(secret)),
            planner,
            menus,
        )
        .await
    }

    async fn request(&self, method: &str) -> Request {
        let (raw, content_type) = self.raw_request(method).await;
        assert_eq!(content_type, "application/json");
        Request {
            stream: raw.stream,
            body: serde_json::from_slice(&raw.body).unwrap(),
        }
    }

    async fn photo(&self) -> Request<ChartPhoto> {
        self.photo_to(CHAT).await
    }

    async fn photo_to(&self, chat_id: i64) -> Request<ChartPhoto> {
        let (raw, content_type) = self.raw_request("sendPhoto").await;
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let prefix = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n{chat_id}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\n"
        );
        let separator = format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"usage.webp\"\r\n\
             Content-Type: image/webp\r\n\r\n"
        );
        let suffix = format!("\r\n--{boundary}--\r\n");
        let payload = raw
            .body
            .strip_prefix(prefix.as_bytes())
            .unwrap()
            .strip_suffix(suffix.as_bytes())
            .unwrap();
        let offset = payload
            .windows(separator.len())
            .position(|bytes| bytes == separator.as_bytes())
            .unwrap();
        let caption = std::str::from_utf8(&payload[..offset]).unwrap();
        let webp = &payload[offset + separator.len()..];
        assert_eq!(&webp[..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        Request {
            stream: raw.stream,
            body: ChartPhoto {
                caption: caption.to_owned(),
                webp: webp.to_vec(),
            },
        }
    }

    async fn raw_request(&self, method: &str) -> (Request<Vec<u8>>, String) {
        let (stream, body, line, content_type) = tokio::time::timeout(DEADLINE, async {
            let mut io = BufReader::new(self.0.accept().await.unwrap().0);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let mut length = None;
            let mut content_type = None;
            loop {
                let mut header = String::new();
                assert!(io.read_line(&mut header).await.unwrap() > 0);
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    }
                    if name.eq_ignore_ascii_case("content-type") {
                        content_type = Some(value.trim().to_owned());
                    }
                }
            }
            let mut body = vec![0; length.unwrap()];
            io.read_exact(&mut body).await.unwrap();
            (io.into_inner(), body, line, content_type.unwrap())
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {method}"));
        let path = line.split_whitespace().nth(1).unwrap();
        assert_eq!(path.rsplit('/').next(), Some(method));
        assert!(
            path == format!("/bot{}/{method}", token()),
            "wrong Bot API path"
        );
        (Request { stream, body }, content_type)
    }

    async fn poll(&self, offset: i64) -> Request {
        let request = self.request("getUpdates").await;
        assert_eq!(
            request.body,
            json!({
                "offset": offset, "limit": 32, "timeout": 20,
                "allowed_updates": ["message", "callback_query"],
            }),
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

struct Request<T = Value> {
    stream: TcpStream,
    body: T,
}

impl<T> Request<T> {
    async fn send(mut self, status: u16, body: Value) {
        let body = body.to_string();
        let wire = format!(
            "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        self.stream.write_all(wire.as_bytes()).await.unwrap();
    }
}

impl Request {
    fn assert_text(&self, text: &str) {
        assert_eq!(
            self.body,
            json!({"chat_id": CHAT, "text": text, "link_preview_options": {"is_disabled": true}}),
        );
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

#[derive(Debug, PartialEq, Eq)]
struct ChartPhoto {
    caption: String,
    webp: Vec<u8>,
}

impl ChartPhoto {
    fn heights(&self) -> Vec<usize> {
        self.bar_heights(24, 696, 246)
    }

    fn bar_heights(&self, left: usize, right: usize, baseline: usize) -> Vec<usize> {
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(&self.webp)).unwrap();
        assert_eq!(decoder.dimensions(), (720, 300));
        assert!(!decoder.has_alpha());
        let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
        decoder.read_image(&mut pixels).unwrap();
        let is_bar = |x: usize, y: usize| {
            let start = (y * 720 + x) * 3;
            pixels[start..start + 3] == [26, 99, 150]
        };
        (left..right)
            .filter(|&x| is_bar(x, baseline - 1) && !is_bar(x - 1, baseline - 1))
            .map(|x| (0..baseline).rev().take_while(|&y| is_bar(x, y)).count())
            .collect()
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
async fn telegram_bot_routes_allowlisted_private_users_to_their_own_chats() {
    let world = World::new().await;
    add_channel(&world).await;
    world.state.identities["a"]
        .store
        .writer()
        .write(chart_sample(1, crate::overview::now_ms() - 30_000, 321, 17))
        .await
        .unwrap();
    let api = FakeApi::new().await;
    let mut config = config();
    config.access = TelegramAccess::Users([201, 202].into_iter().collect());
    let bot = api.launch(&world, Some(&config)).await.unwrap();
    let to = |id, chat, sender, text| {
        let mut update = message(id, text);
        update["message"]["chat"]["id"] = json!(chat);
        update["message"]["from"]["id"] = json!(sender);
        update
    };
    api.poll(-32)
        .await
        .updates(vec![
            to(1, 201, 202, "/status"),
            to(2, 203, 203, "/status"),
            to(3, 201, 201, "/status"),
            to(4, 202, 202, "/help"),
            to(5, 202, 202, "/chart 1h"),
        ])
        .await;
    let status = format!("Status: 0 recorded items{NO_OBSERVATIONS}");
    for (id, text) in [(201, status.as_str()), (202, HELP)] {
        let response = api.request("sendMessage").await;
        assert_eq!(response.body["chat_id"], id);
        assert_eq!(response.body["text"], text);
        response.send(200, json!({"ok": true})).await;
    }
    let doc = api.photo_to(202).await;
    assert_eq!(doc.body.heights(), [152]);
    assert!(doc.body.caption.contains("338 raw tokens"));
    doc.send(200, json!({"ok": true})).await;
    api.poll(6).await.stop(bot).await;
    world.close().await;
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
    mismatch.access = TelegramAccess::Legacy {
        chat_id: CHAT + 1,
        sender_id: SENDER,
    };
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
    api.reply(&format!("Status: 0 recorded items{NO_OBSERVATIONS}"))
        .await;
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
    api.reply(HELP).await;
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
    api.reply(HELP).await;
    api.reply(
        "Queue: 1 repositories\nalpha: Backlog 0 Ready 1 In progress 0 Verify 0 Done 0 Needs you 0",
    )
    .await;
    api.reply(&format!(
        "Status: 1 recorded items\nready: 1{NO_OBSERVATIONS}"
    ))
    .await;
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
    api.reply(&format!("Status: 0 recorded items{NO_OBSERVATIONS}"))
        .await;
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

fn chart_sample(id: u64, ts_ms: i64, input: u64, cached: u64) -> Vec<Write> {
    crate::view_tests::message(id, "private-chart-session", ts_ms, input, cached)
}

#[tokio::test]
async fn telegram_chart_bounds_the_attachment() {
    let world = World::new().await;
    let now = crate::overview::now_ms();
    let writes = (0..60)
        .flat_map(|i| {
            chart_sample(
                i,
                now - 30_000 - i64::try_from(i).unwrap() * 60_000,
                321,
                17,
            )
        })
        .collect();
    world.state.identities["a"]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/tokens"), message(2, "/chart 1h")])
        .await;
    api.reply(
        "Recorded usage: 60 messages\nInput: 19260\nOutput: 0\nCache read: 1020\n\
         Cache write (5m): 0\nCache write (1h): 0",
    )
    .await;
    let doc = api.photo().await;
    let heights = doc.body.heights();
    assert!(
        (1..=2).contains(&heights.len()),
        "range spans at most two UTC hours"
    );
    assert_eq!(heights.iter().copied().max(), Some(152));
    assert_eq!(
        doc.body.caption,
        "Recorded usage (last hour): 60 messages, 20280 raw tokens.\n\
         Recorded raw tokens by provider: Claude 20280. Local coverage may be incomplete."
    );
    assert!(doc.body.webp.len() < 16 * 1024);
    assert!(!doc.body.caption.contains("private-chart-session"));
    doc.send(200, json!({"ok": true})).await;
    api.poll(3).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_chart_labels_missing_data() {
    let world = World::new().await;
    let now = crate::overview::now_ms();
    for (identity, at, input) in [("a", now - 7_200_000, 0), ("b", now - 30_000, 9_999)] {
        world.state.identities[identity]
            .store
            .writer()
            .write(chart_sample(1, at, input, 0))
            .await
            .unwrap();
    }
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/chart 1h"),
            message(2, "/chart 24h"),
            message(3, "/chart 30d"),
            message(4, "/chart"),
        ])
        .await;
    api.reply("Usage unavailable (last hour): no recorded samples.")
        .await;
    let doc = api.photo().await;
    assert_eq!(doc.body.heights(), [2]);
    assert_eq!(
        doc.body.caption,
        "Recorded usage (last 24 hours): 1 message, 0 raw tokens.\n\
         Recorded raw tokens by provider: Claude 0. Local coverage may be incomplete."
    );
    doc.send(200, json!({"ok": true})).await;
    for _ in 0..2 {
        api.reply(CHART_HELP).await;
    }
    api.poll(5).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_chart_requires_authorized_updates() {
    let world = World::new().await;
    world.state.identities["a"]
        .store
        .writer()
        .write(chart_sample(1, crate::overview::now_ms(), 312, 0))
        .await
        .unwrap();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    let mut group = message(1, "/chart 1h");
    group["message"]["chat"]["type"] = json!("group");
    let mut foreign_sender = message(2, "/chart 1h");
    foreign_sender["message"]["from"]["id"] = json!(SENDER + 1);
    let mut foreign_chat = message(3, "/chart 1h");
    foreign_chat["message"]["chat"]["id"] = json!(CHAT + 1);
    api.poll(-32)
        .await
        .updates(vec![group, foreign_sender, foreign_chat])
        .await;
    let next = api.poll(4).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    next.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_chart_retries_only_explicit_rate_limits() {
    let world = World::new().await;
    world.state.identities["a"]
        .store
        .writer()
        .write(chart_sample(1, crate::overview::now_ms(), 312, 0))
        .await
        .unwrap();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/chart 1h")])
        .await;
    let limited = json!({
        "ok": false, "description": token(), "parameters": {"retry_after": 1},
    });
    let doc = api.photo().await;
    let body = ChartPhoto {
        caption: doc.body.caption.clone(),
        webp: doc.body.webp.clone(),
    };
    let at = Instant::now();
    doc.send(429, limited.clone()).await;
    let retry = api.photo().await;
    assert!(at.elapsed() >= Duration::from_secs(1));
    assert_eq!(retry.body, body);
    retry.send(429, limited).await;
    api.poll(2)
        .await
        .updates(vec![message(2, "/chart 1h")])
        .await;
    drop(api.photo().await);
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 2);
    api.poll(3).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_chart_api_errors_discard_remote_details() {
    let api = FakeApi::new().await;
    let bot = Telegram::loopback_for_test(
        api.0.local_addr().unwrap().port(),
        &[("chat".to_owned(), CHAT.to_string())].into(),
        Some(&token()),
    )
    .unwrap();
    let send = blocking(move || {
        let mut webp = Vec::new();
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&[0; 3], 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        bot.reply_chart(CHAT, "Recorded usage", &webp)
    });
    let (result, ()) = tokio::join!(send, async {
        api.photo()
            .await
            .send(400, json!({"ok": false, "description": token()}))
            .await;
    });
    let error = result.unwrap_err();
    assert_eq!(error, BotError::Rejected(400));
    assert!(!format!("{error:?}").contains(&token()));
}
