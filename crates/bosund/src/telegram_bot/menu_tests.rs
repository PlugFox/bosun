//! Menu navigation and callback handling over a synthetic Bot API.

use std::collections::BTreeMap;

use bosun_git::Git;
use bosun_store::{BatchCheckCommit, BatchCheckOutcome, CardColumn};

use super::query_tests::{card, seed};
use super::*;
use crate::overview::now_ms;
use crate::view_tests::batch_check::fixture_commit;

const MENU_MESSAGE: i64 = 404;

pub(super) fn callback(id: i64, chat: i64, sender: i64, data: &str) -> Value {
    json!({
        "update_id": id,
        "callback_query": {
            "id": id.to_string(),
            "from": {"id": sender, "is_bot": false},
            "message": {
                "message_id": MENU_MESSAGE,
                "chat": {"id": chat, "type": "private"},
                "date": now_s(),
                "from": {"id": BOT_ID, "is_bot": true},
            },
            "chat_instance": "mock-private-chat",
            "data": data,
        },
    })
}

pub(super) fn buttons(body: &Value) -> BTreeMap<String, String> {
    assert_eq!(body["link_preview_options"], json!({"is_disabled": true}));
    assert!(body.get("parse_mode").is_none());
    assert!(body["text"].as_str().unwrap().encode_utf16().count() <= telegram::TEXT_CAP);
    let mut handles = BTreeMap::new();
    for row in body["reply_markup"]["inline_keyboard"].as_array().unwrap() {
        for button in row.as_array().unwrap() {
            let label = button["text"].as_str().unwrap();
            let data = button["callback_data"].as_str().unwrap();
            assert!((1..=64).contains(&data.len()));
            assert!(data.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(!handles.values().any(|value| value == data));
            assert!(handles.insert(label.to_owned(), data.to_owned()).is_none());
        }
    }
    handles
}

pub(super) async fn menu_reply(api: &FakeApi, chat: i64) -> Request {
    let reply = api.request("sendMessage").await;
    assert_eq!(reply.body["chat_id"], chat);
    assert_eq!(reply.body["text"], "Choose a report.");
    assert_eq!(
        buttons(&reply.body)
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "Attention",
            "Batch check",
            "Delivery 30d",
            "Delivery 7d",
            "Queue",
            "Status",
            "Tokens",
        ],
    );
    reply
}

pub(super) async fn delivered(reply: Request, chat: i64) {
    reply
        .send(
            200,
            json!({"ok": true, "result": {"message_id": MENU_MESSAGE, "chat": {"id": chat}}}),
        )
        .await;
}

async fn ack(api: &FakeApi, update: i64, notice: Option<&str>) -> Request {
    let ack = api.request("answerCallbackQuery").await;
    let mut body = json!({"callback_query_id": update.to_string()});
    if let Some(notice) = notice {
        body["text"] = json!(notice);
    }
    assert_eq!(ack.body, body);
    ack
}

pub(super) async fn accepted(api: &FakeApi, update: i64, notice: Option<&str>) {
    ack(api, update, notice)
        .await
        .send(200, json!({"ok": true, "result": true}))
        .await;
}

async fn edit(api: &FakeApi) -> Request {
    let edit = api.request("editMessageText").await;
    assert_eq!(edit.body["chat_id"], CHAT);
    assert_eq!(edit.body["message_id"], MENU_MESSAGE);
    buttons(&edit.body);
    edit
}

async fn poll_after_cooldown(api: &FakeApi, offset: i64) -> Request {
    let poll = api.poll(offset).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    poll
}

async fn batch_world(repos: &[(&str, &[&str])], enabled: &str) -> World {
    let mut world = World::with(repos).await;
    let path = world.dir.path().join("config.toml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    let worktrees = world.dir.path().join("check-worktrees");
    let _ = write!(
        config,
        "[repo.{enabled}.post_batch]\ncommand = 'synthetic check'\n\
         [repo.{enabled}.worktree]\nroot = '{}'\n\
         [repo.{enabled}.landing]\ntarget = 'landed'\n",
        worktrees.display()
    );
    std::fs::write(path, config).unwrap();
    world.restart().await;
    add_channel(&world).await;
    world
}

fn batch_repo(world: &World, repo: &str) -> Git {
    let git = Git::new(world.dir.path().join(repo));
    git.run(
        &["init", "--quiet", "--template=", "--initial-branch=landed"],
        None,
    )
    .unwrap();
    git
}

#[tokio::test]
async fn telegram_batch_status_command_and_menu_show_only_the_selected_tip() {
    let world = batch_world(&[("a", &["alpha", "gamma"]), ("b", &["beta"])], "gamma").await;
    let git = batch_repo(&world, "gamma");
    let old = fixture_commit(&git, "Previously passed landing");
    let tip = fixture_commit(&git, "Unchecked landing");
    git.run(&["checkout", "--quiet", "--detach", &old], None)
        .unwrap();
    let writer = world.state.identities["a"].store.writer();
    let at = now_ms() - 10_000;
    let previous = writer
        .queue_batch_check("gamma", &BatchCheckCommit::parse(&old).unwrap(), at)
        .await
        .unwrap()
        .unwrap();
    assert!(writer.start_batch_check(&previous, at + 100).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&previous, at + 200, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );

    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/batch gamma"),
            message(2, "/menu gamma"),
            message(3, "/batch"),
            message(4, "/batch beta"),
            message(5, "/batch alpha"),
            message(6, "/batch gamma extra"),
            message(7, "/menu"),
        ])
        .await;
    let expected = format!("Batch check for gamma ({}) - unchecked", &tip[..8]);
    api.reply(&expected).await;
    let menu = menu_reply(&api, CHAT).await;
    let scoped = buttons(&menu.body);
    delivered(menu, CHAT).await;
    let choose = "Choose a repository with /batch [repo] or /menu [repo].";
    api.reply(choose).await;
    api.reply("Unknown repository. Use its exact configured name or check /queue.")
        .await;
    api.reply("Batch check for alpha - disabled for this repository")
        .await;
    api.reply("Usage: /batch [repo].").await;
    let menu = menu_reply(&api, CHAT).await;
    let unscoped = buttons(&menu.body);
    delivered(menu, CHAT).await;

    api.poll(8)
        .await
        .updates(vec![callback(8, CHAT, SENDER, &scoped["Batch check"])])
        .await;
    accepted(&api, 8, None).await;
    let checked = edit(&api).await;
    assert_eq!(checked.body["text"], expected);
    let keyboard = buttons(&checked.body);
    assert!(!keyboard.contains_key("Next page"));
    assert!(keyboard.contains_key("Refresh"));
    delivered(checked, CHAT).await;

    poll_after_cooldown(&api, 9)
        .await
        .updates(vec![callback(9, CHAT, SENDER, &unscoped["Batch check"])])
        .await;
    accepted(&api, 9, None).await;
    let unselected = edit(&api).await;
    assert_eq!(unselected.body["text"], choose);
    delivered(unselected, CHAT).await;
    api.poll(10).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_batch_status_rejects_other_chats_and_unapproved_commands() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let mut config = config();
    config.access = TelegramAccess::Users([CHAT, SENDER].into_iter().collect());
    let bot = api.launch(&world, Some(&config)).await.unwrap();
    let mut open = message(1, "/menu");
    open["message"]["from"]["id"] = json!(CHAT);
    api.poll(-32).await.updates(vec![open]).await;
    let menu = menu_reply(&api, CHAT).await;
    let batch = buttons(&menu.body)["Batch check"].clone();
    delivered(menu, CHAT).await;

    let mut unapproved = message(3, "/batch alpha");
    unapproved["message"]["chat"]["id"] = json!(SENDER + 1);
    unapproved["message"]["from"]["id"] = json!(SENDER + 1);
    api.poll(2)
        .await
        .updates(vec![
            message(2, "/batch alpha"), // Sender differs from the allowlisted private chat.
            unapproved,
            callback(4, CHAT, SENDER, &batch),
            callback(5, SENDER, SENDER, &batch),
        ])
        .await;
    accepted(&api, 5, Some(menu::DISMISSED)).await;
    let poll = api.poll(6).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    poll.updates(vec![callback(6, CHAT, CHAT, &batch)]).await;
    accepted(&api, 6, None).await;
    let status = edit(&api).await;
    assert_eq!(
        status.body["text"],
        "Batch check for alpha - disabled for this repository"
    );
    delivered(status, CHAT).await;
    api.poll(7).await.stop(bot).await;
    world.close().await;
}

async fn batch_reply(api: &FakeApi, tip: &str, state: &str, timing: &[&str]) {
    let reply = api.request("sendMessage").await;
    let text = reply.body["text"].as_str().unwrap();
    reply.assert_text(text);
    assert!(text.len() < 240);
    let mut lines = text.lines();
    let title = format!("Batch check for alpha ({}) - {state}", &tip[..8]);
    assert_eq!(lines.next(), Some(title.as_str()));
    for label in timing {
        let age = lines
            .next()
            .unwrap()
            .strip_prefix(label)
            .unwrap()
            .strip_suffix("s ago")
            .unwrap();
        assert!(age.parse::<u64>().is_ok());
    }
    assert_eq!(lines.next(), None);
    reply.send(200, json!({"ok": true})).await;
}

#[tokio::test]
async fn telegram_batch_status_reports_lifecycle_and_timing_without_diagnostics() {
    let world = batch_world(&[("a", &["alpha"])], "alpha").await;
    let git = batch_repo(&world, "alpha");
    let writer = world.state.identities["a"].store.writer();
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/batch")])
        .await;
    api.reply("Batch check for alpha - local tip unavailable")
        .await;

    for (index, (outcome, state)) in [
        (BatchCheckOutcome::Failed { exit_code: Some(1) }, "failed"),
        (BatchCheckOutcome::Passed, "passed"),
        (BatchCheckOutcome::Interrupted, "interrupted"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 2 + i64::try_from(index).unwrap() * 3;
        let tip = fixture_commit(&git, state);
        let at = now_ms() - 10_000;
        let attempt = writer
            .queue_batch_check("alpha", &BatchCheckCommit::parse(&tip).unwrap(), at)
            .await
            .unwrap()
            .unwrap();
        api.poll(id)
            .await
            .updates(vec![message(id, "/batch")])
            .await;
        batch_reply(&api, &tip, "queued", &["Queued "]).await;
        assert!(
            writer
                .start_batch_check(&attempt, at + 1_000)
                .await
                .unwrap()
        );
        api.poll(id + 1)
            .await
            .updates(vec![message(id + 1, "/batch")])
            .await;
        batch_reply(&api, &tip, "running", &["Queued ", "Started "]).await;
        assert!(
            writer
                .finish_batch_check(&attempt, at + 2_000, outcome, "synthetic private output")
                .await
                .unwrap()
        );
        api.poll(id + 2)
            .await
            .updates(vec![message(id + 2, "/batch")])
            .await;
        batch_reply(&api, &tip, state, &["Queued ", "Started ", "Finished "]).await;
    }
    api.poll(11).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_menu_acknowledges_before_reading() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/help"), message(2, "/menu")])
        .await;
    assert!(HELP.split_whitespace().any(|word| word == "/menu"));
    api.reply(HELP).await;
    let reply = menu_reply(&api, CHAT).await;
    let home = buttons(&reply.body);
    delivered(reply, CHAT).await;

    let limited = json!({"ok": false, "error_code": 429, "parameters": {"retry_after": 1}});
    api.poll(3)
        .await
        .updates(vec![callback(3, CHAT, SENDER, &home["Status"])])
        .await;
    let request = ack(&api, 3, None).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    let at = Instant::now();
    request.send(429, limited.clone()).await;
    accepted(&api, 3, None).await;
    assert!(at.elapsed() >= Duration::from_secs(1));
    let first = edit(&api).await;
    let first_body = first.body.clone();
    assert!(
        first_body["text"]
            .as_str()
            .unwrap()
            .starts_with("Status: 0 recorded items")
    );
    let at = Instant::now();
    first.send(429, limited).await;
    let retry = edit(&api).await;
    assert!(at.elapsed() >= Duration::from_secs(1));
    assert_eq!(retry.body, first_body);
    delivered(retry, CHAT).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 1);

    api.poll(4)
        .await
        .updates(vec![callback(4, CHAT, SENDER, &home["Tokens"])])
        .await;
    ack(&api, 4, None)
        .await
        .send(200, json!({"ok": true, "result": false}))
        .await;
    api.poll(5)
        .await
        .updates(vec![callback(5, CHAT, SENDER, &home["Tokens"])])
        .await;
    accepted(&api, 5, None).await;
    let tokens = edit(&api).await;
    assert_eq!(
        tokens.body["text"],
        "Usage unavailable (no recorded messages)."
    );
    assert!(buttons(&tokens.body).contains_key("Refresh"));
    delivered(tokens, CHAT).await;
    poll_after_cooldown(&api, 6)
        .await
        .updates(vec![callback(6, CHAT, SENDER, &home["Attention"])])
        .await;
    accepted(&api, 6, None).await;
    let attention = edit(&api).await;
    assert_eq!(attention.body["text"], "Attention: 0 cards");
    assert!(buttons(&attention.body).contains_key("Refresh"));
    delivered(attention, CHAT).await;
    let pending = api.poll(7).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 3);
    pending.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_menu_pages_and_refreshes_scoped_reports() {
    let world = World::with(&[("a", &["alpha"]), ("b", &["beta"])]).await;
    seed(
        &world,
        "a",
        (1..=9)
            .map(|id| card(id, "alpha", CardColumn::Ready, "Private title"))
            .chain([card(10, "alpha", CardColumn::NeedsYou, "Private question")])
            .collect(),
    )
    .await;
    seed(
        &world,
        "b",
        vec![card(11, "beta", CardColumn::Ready, "Other identity")],
    )
    .await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32).await.updates(vec![message(1, "/menu")]).await;
    let reply = menu_reply(&api, CHAT).await;
    let home = buttons(&reply.body);
    delivered(reply, CHAT).await;

    api.poll(2)
        .await
        .updates(vec![callback(2, CHAT, SENDER, &home["Queue"])])
        .await;
    accepted(&api, 2, None).await;
    let first = edit(&api).await;
    let text = first.body["text"].as_str().unwrap();
    assert!(text.contains("Ready: 9 cards"));
    assert_eq!(
        text.lines().filter(|line| line.starts_with("C-")).count(),
        8
    );
    for excluded in ["C-9 ", "C-10 ", "C-11 ", "Private", "beta"] {
        assert!(!text.contains(excluded), "{excluded} appeared in {text}");
    }
    let next = buttons(&first.body)["Next page"].clone();
    delivered(first, CHAT).await;

    let page = callback(3, CHAT, SENDER, &next);
    poll_after_cooldown(&api, 3)
        .await
        .updates(vec![page.clone(), page, callback(4, CHAT, SENDER, &next)])
        .await;
    accepted(&api, 3, None).await;
    let last = edit(&api).await;
    let last_body = last.body.clone();
    assert!(last_body["text"].as_str().unwrap().contains("C-9 "));
    assert!(!buttons(&last_body).contains_key("Next page"));
    delivered(last, CHAT).await;
    accepted(&api, 4, Some(menu::DISMISSED)).await;

    poll_after_cooldown(&api, 5)
        .await
        .updates(vec![callback(5, CHAT, SENDER, &next)])
        .await;
    accepted(&api, 5, None).await;
    let clamped = edit(&api).await;
    assert_eq!(clamped.body, last_body);
    clamped
        .send(400, json!({
            "ok": false, "error_code": 400, "description": "Bad Request: message is not modified",
        }))
        .await;

    let reader = world.state.identities["a"].store.reader();
    let counts = reader.card_column_counts("alpha").await.unwrap();
    assert!(counts.contains(&(CardColumn::Ready, 9)));
    assert!(counts.contains(&(CardColumn::NeedsYou, 1)));
    seed(
        &world,
        "a",
        vec![card(12, "alpha", CardColumn::Ready, "New card")],
    )
    .await;
    poll_after_cooldown(&api, 6)
        .await
        .updates(vec![callback(
            6,
            CHAT,
            SENDER,
            &buttons(&last_body)["Refresh"],
        )])
        .await;
    accepted(&api, 6, None).await;
    let refreshed = edit(&api).await;
    assert!(
        refreshed.body["text"]
            .as_str()
            .unwrap()
            .contains("Ready: 10 cards")
    );
    assert!(buttons(&refreshed.body).contains_key("Next page"));
    delivered(refreshed, CHAT).await;

    let pending = api.poll(7).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 4);
    pending.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_menu_rejects_foreign_and_invalid_handles() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let mut config = config();
    config.access = TelegramAccess::Users([CHAT, SENDER].into_iter().collect());
    config.draft_enabled = true;
    let bot = api.launch(&world, Some(&config)).await.unwrap();
    let mut open = message(1, "/menu");
    open["message"]["from"]["id"] = json!(CHAT);
    api.poll(-32).await.updates(vec![open]).await;
    let reply = menu_reply(&api, CHAT).await;
    let status = buttons(&reply.body)["Status"].clone();
    delivered(reply, CHAT).await;

    let mut group = callback(2, CHAT, CHAT, &status);
    group["callback_query"]["message"]["chat"]["type"] = json!("group");
    let wrong_sender = callback(3, CHAT, SENDER, &status);
    let foreign = callback(4, SENDER, SENDER, &status);
    let mut wrong_message = callback(5, CHAT, CHAT, &status);
    wrong_message["callback_query"]["message"]["message_id"] = json!(MENU_MESSAGE + 1);
    let mut inaccessible = callback(6, CHAT, CHAT, &status);
    inaccessible["callback_query"]["message"]["date"] = json!(0);
    let mut inline = callback(7, CHAT, CHAT, &status);
    inline["callback_query"]
        .as_object_mut()
        .unwrap()
        .remove("message");
    inline["callback_query"]["inline_message_id"] = json!("synthetic-inline-message");
    let mut forged = status.clone();
    forged.replace_range(..1, if forged.starts_with('0') { "1" } else { "0" });
    api.poll(2)
        .await
        .updates(vec![
            group,
            wrong_sender,
            foreign,
            wrong_message,
            inaccessible,
            inline,
            callback(8, CHAT, CHAT, &forged),
            callback(9, CHAT, CHAT, "/draft_confirm synthetic"),
            callback(10, CHAT, CHAT, &"😀".repeat(17)),
        ])
        .await;
    for update in [4, 5, 6, 8, 9, 10] {
        accepted(&api, update, Some(menu::DISMISSED)).await;
    }
    let pending = api.poll(11).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    pending.stop(bot).await;
    assert_eq!(
        world.state.identities["a"]
            .store
            .reader()
            .item_counts()
            .await
            .unwrap(),
        []
    );
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_menu_deduplicates_callbacks_after_restart() {
    let mut world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32).await.updates(vec![message(1, "/menu")]).await;
    let reply = menu_reply(&api, CHAT).await;
    let status = buttons(&reply.body)["Status"].clone();
    delivered(reply, CHAT).await;
    let tap = callback(2, CHAT, SENDER, &status);
    api.poll(2).await.updates(vec![tap.clone()]).await;
    accepted(&api, 2, None).await;
    delivered(edit(&api).await, CHAT).await;
    api.poll(3).await.stop(bot).await;

    world.restart().await;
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
    resumed
        .updates(vec![tap, callback(3, CHAT, SENDER, &status)])
        .await;
    accepted(&api, 3, Some(menu::DISMISSED)).await;
    let pending = api.poll(4).await;
    assert_eq!(offset, 3);
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    pending.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_menu_dismisses_expired_and_ambiguously_delivered_buttons() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api
        .launch_with_menus(
            &world,
            Some(&config()),
            None,
            menu::Menus::new(Duration::ZERO),
        )
        .await
        .unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/menu"), message(2, "/menu")])
        .await;
    let reply = menu_reply(&api, CHAT).await;
    let expired = buttons(&reply.body)["Queue"].clone();
    delivered(reply, CHAT).await;
    let second = menu_reply(&api, CHAT).await;
    let ambiguous = buttons(&second.body)["Queue"].clone();
    drop(second);
    api.poll(3)
        .await
        .updates(vec![
            callback(3, CHAT, SENDER, &expired),
            callback(4, CHAT, SENDER, &ambiguous),
        ])
        .await;
    accepted(&api, 3, Some(menu::DISMISSED)).await;
    accepted(&api, 4, Some(menu::DISMISSED)).await;
    let pending = api.poll(5).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 0);
    pending.stop(bot).await;
    world.close().await;
}
