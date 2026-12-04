//! Draft approval over the synthetic Bot API and the identity's local board.

use std::collections::VecDeque;

use bosun_store::{CardActor, CardColumn, CardOrigin, CardRow, NewCard};
use tokio::sync::mpsc;

use super::*;

const VALID: &str = r#"{"title":"Synthetic draft","body":"First step.\nSecond step."}"#;
const CREATED: &str = "Backlog draft created.";
const REJECTED: &str = "No current draft matches that confirmation.";
const BODY_SENTINEL: &str = "synthetic existing body sentinel";
const HISTORY_SENTINEL: &str = "synthetic previous Telegram message sentinel";

enum Response {
    Json(String),
    Error,
    Delayed,
}

struct FakePlanner {
    responses: VecDeque<Response>,
    inputs: mpsc::UnboundedSender<draft::Input>,
}

impl draft::Planner for FakePlanner {
    fn suggest(&mut self, input: draft::Input) -> draft::Plan<'_> {
        let _ = self.inputs.send(input);
        let response = self.responses.pop_front().expect("unexpected planner call");
        Box::pin(async move {
            match response {
                Response::Json(json) => Ok(json),
                Response::Error => Err(draft::Unavailable),
                Response::Delayed => {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    Ok(VALID.to_owned())
                }
            }
        })
    }
}

fn fake(
    responses: impl IntoIterator<Item = Response>,
) -> (
    Box<dyn draft::Planner>,
    mpsc::UnboundedReceiver<draft::Input>,
) {
    let (inputs, received) = mpsc::unbounded_channel();
    (
        Box::new(FakePlanner {
            responses: responses.into_iter().collect(),
            inputs,
        }),
        received,
    )
}

fn valid() -> Response {
    Response::Json(VALID.to_owned())
}

fn pilot() -> TelegramBot {
    TelegramBot {
        draft_enabled: true,
        ..config()
    }
}

fn adapter() -> TelegramBot {
    TelegramBot {
        draft_planner: TelegramDraftPlanner::Fake,
        ..pilot()
    }
}

fn from(id: i64, user: i64, text: &str) -> Value {
    let mut update = message(id, text);
    update["message"]["chat"]["id"] = json!(user);
    update["message"]["from"]["id"] = json!(user);
    update
}

fn reader(world: &World) -> &Reader {
    world.state.identities["a"].store.reader()
}

async fn cards(world: &World) -> Vec<CardRow> {
    reader(world).cards(None, false).await.unwrap()
}

async fn seed(world: &World, identity: &str, count: u64, title: &str) {
    world.state.identities[identity]
        .store
        .writer()
        .write(
            (1..=count)
                .map(|id| {
                    Write::CardCreated(NewCard {
                        key: format!("fixture-{id}"),
                        id: Some(id),
                        repo: "alpha".to_owned(),
                        title: title.to_owned(),
                        body: BODY_SENTINEL.to_owned(),
                        column: CardColumn::Ready,
                        labels: vec!["synthetic-label".to_owned()],
                        origin: CardOrigin::User,
                        origin_key: None,
                        actor: CardActor::User,
                        at_ms: 1,
                    })
                })
                .collect(),
        )
        .await
        .unwrap();
}

fn confirmation(preview: &str) -> String {
    let code = preview
        .lines()
        .nth(1)
        .unwrap()
        .strip_prefix("/draft_confirm ")
        .unwrap();
    assert_eq!(code.len(), 32);
    assert!(
        code.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    code.to_owned()
}

async fn preview(api: &FakeApi) -> String {
    preview_text(api, "Synthetic draft", "First step.\nSecond step.").await
}

async fn preview_text(api: &FakeApi, title: &str, body: &str) -> String {
    let reply = api.request("sendMessage").await;
    let code = confirmation(reply.body["text"].as_str().unwrap());
    reply.assert_text(&format!(
        "Draft preview for Backlog. To create it within 5 minutes, send:\n/draft_confirm {code}\n\n\
         > {title}\n> {}",
        body.replace('\n', "\n> "),
    ));
    reply.send(200, json!({"ok": true})).await;
    code
}

#[tokio::test]
async fn telegram_draft_preview_does_not_write() {
    let world = World::new().await;
    seed(&world, "a", 1, "Synthetic existing title").await;
    let before = cards(&world).await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, mut inputs) = fake([valid()]);
    let bot = api
        .launch_with_planner(&world, Some(&adapter()), Some(planner))
        .await
        .unwrap();

    let suggestion = "Review the notes\n/ready 1";
    api.poll(-32)
        .await
        .updates(vec![message(1, &format!("/draft {suggestion}"))])
        .await;
    preview(&api).await;
    api.poll(2).await.stop(bot).await;
    let after = cards(&world).await;
    let input = inputs.try_recv().unwrap();
    world.close().await;

    assert_eq!(before, after, "preview must leave the board intact");
    assert_eq!(
        serde_json::to_value(input).unwrap(),
        json!({"suggestion": suggestion, "board": null})
    );
}

#[tokio::test]
async fn telegram_draft_confirmation_is_single_use() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, _) = fake([valid()]);
    let bot = api
        .launch_with_planner(&world, Some(&adapter()), Some(planner))
        .await
        .unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/draft Draft a note")])
        .await;
    let command = format!("/draft_confirm {}", preview(&api).await);
    api.poll(2)
        .await
        .updates(vec![
            message(2, "/draft_confirm incorrect"),
            message(3, &format!("{command} extra")),
        ])
        .await;
    api.reply(REJECTED).await;
    api.reply(REJECTED).await;
    let next = api.poll(4).await;
    assert_eq!(cards(&world).await, []);

    next.updates(vec![message(4, &command)]).await;
    api.reply(CREATED).await;
    let next = api.poll(5).await;
    let created = cards(&world).await;
    let [card] = created.as_slice() else {
        panic!("expected exactly one draft: {created:?}");
    };
    assert_eq!(card.column, CardColumn::Backlog);
    assert_eq!(card.title, "Synthetic draft");
    assert_eq!(card.body, "First step.\nSecond step.");
    assert_eq!(card.repo, "");
    assert_eq!(card.labels, [] as [String; 0]);

    // A new Telegram update with the same confirmation must fail independently of inbox dedup.
    next.updates(vec![message(5, &command)]).await;
    let reply = api.request("sendMessage").await;
    let text = reply.body["text"].clone();
    reply.send(200, json!({"ok": true})).await;
    api.poll(6).await.stop(bot).await;
    let after = cards(&world).await;
    let items = reader(&world).item_counts().await.unwrap();
    world.close().await;

    assert_eq!(after.len(), 1, "replay must not create another card");
    assert_eq!(after, created);
    assert_eq!(text, REJECTED);
    assert_eq!(items, []);
}

#[tokio::test]
async fn telegram_follow_draft_requires_explicit_opt_in() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, _) = fake([]);
    assert!(
        api.launch_with_planner(&world, None, Some(planner))
            .await
            .is_none()
    );

    let (planner, _) = fake([]);
    let off = TelegramBot {
        draft_include_titles: true,
        draft_planner: TelegramDraftPlanner::Fake,
        ..config()
    };
    let bot = api
        .launch_with_planner(&world, Some(&off), Some(planner))
        .await
        .unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/draft Draft a note"),
            message(2, "/draft_confirm code"),
            message(3, "/draft_cancel"),
            message(4, "/help"),
        ])
        .await;
    api.reply(HELP).await;
    api.poll(5).await.stop(bot).await;
    assert_eq!(cards(&world).await, []);
    world.close().await;
}

#[tokio::test]
async fn telegram_tool_free_planner_requires_current_confirmation_from_its_owner() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, mut inputs) = fake([valid()]);
    let config = TelegramBot {
        access: TelegramAccess::Users([CHAT, CHAT + 1].into_iter().collect()),
        ..adapter()
    };
    let bot = api
        .launch_with_planner(&world, Some(&config), Some(planner))
        .await
        .unwrap();
    let mut group = from(1, CHAT, "/draft Group suggestion");
    group["message"]["chat"]["type"] = json!("group");
    let mut foreign = message(2, "/draft Foreign suggestion");
    foreign["message"]["from"]["id"] = json!(SENDER + 1);
    api.poll(-32)
        .await
        .updates(vec![
            group,
            foreign,
            from(3, CHAT, "/draft Private suggestion"),
        ])
        .await;
    let code = preview(&api).await;
    let command = format!("/draft_confirm {code}");
    let mut wrong_chat = from(5, CHAT, &command);
    wrong_chat["message"]["chat"]["id"] = json!(CHAT + 1);
    api.poll(4)
        .await
        .updates(vec![
            from(4, CHAT + 1, &command),
            wrong_chat,
            from(6, CHAT, "/draft_confirm bad"),
        ])
        .await;
    let rejected = api.request("sendMessage").await;
    assert_eq!(rejected.body["chat_id"], CHAT + 1);
    assert_eq!(rejected.body["text"], REJECTED);
    rejected.send(200, json!({"ok": true})).await;
    api.reply(REJECTED).await;
    let next = api.poll(7).await;
    assert!(
        cards(&world).await.is_empty(),
        "adapter preview wrote before confirmation"
    );
    let input = inputs.try_recv().unwrap();
    assert_eq!(input.suggestion, "Private suggestion");
    assert!(inputs.try_recv().is_err());
    next.updates(vec![from(7, CHAT, &command), from(8, CHAT, &command)])
        .await;
    api.reply(CREATED).await;
    api.reply(REJECTED).await;
    api.poll(9).await.stop(bot).await;
    let saved = cards(&world).await;
    let [card] = saved.as_slice() else {
        panic!("expected one saved card: {saved:?}")
    };
    assert_eq!(card.column, CardColumn::Backlog);
    assert_eq!(card.repo, "");
    assert_eq!(card.title, "Synthetic draft");
    assert_eq!(card.body, "First step.\nSecond step.");
    world.close().await;
}

#[tokio::test]
async fn telegram_tool_free_planner_receives_only_bounded_selected_board_fields() {
    let world = World::with(&[("a", &["alpha", "alpine"]), ("b", &["beta"])]).await;
    let title = "界".repeat(100);
    seed(&world, "a", 26, &title).await;
    seed(&world, "b", 1, "Synthetic other identity title").await;
    query_tests::seed(
        &world,
        "a",
        vec![
            query_tests::card(
                27,
                "alpine",
                CardColumn::Backlog,
                "Synthetic other repository title",
            ),
            Write::CardCommented {
                card: 1,
                author: "synthetic".to_owned(),
                key: None,
                body: "synthetic comment history sentinel".to_owned(),
                upsert: false,
                actor: CardActor::User,
                at_ms: 2,
            },
        ],
    )
    .await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, mut inputs) = fake([valid(), valid()]);
    let config = TelegramBot {
        draft_include_titles: true,
        ..adapter()
    };
    let bot = api
        .launch_with_planner(&world, Some(&config), Some(planner))
        .await
        .unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, &format!("/draft {HISTORY_SENTINEL}")),
            message(2, "/draft --repo beta Outside this identity"),
            message(3, "/draft --repo alpha Draft a note"),
        ])
        .await;
    preview(&api).await;
    api.reply("Unknown repository. Use its exact configured name.")
        .await;
    preview(&api).await;
    api.poll(4).await.stop(bot).await;
    let first = serde_json::to_value(inputs.try_recv().unwrap()).unwrap();
    assert_eq!(
        first,
        json!({"suggestion": HISTORY_SENTINEL, "board": null})
    );
    let selected = serde_json::to_value(inputs.try_recv().unwrap()).unwrap();
    assert!(inputs.try_recv().is_err());
    world.close().await;

    let expected = (1..=24)
        .map(|id| json!({"id": id, "state": "ready", "title": "界".repeat(80)}))
        .collect::<Vec<_>>();
    let wire = selected.to_string();
    assert!(
        !wire.contains(BODY_SENTINEL),
        "an existing card body reached the adapter"
    );
    assert!(!wire.contains(HISTORY_SENTINEL));
    assert_eq!(
        selected,
        json!({"suggestion": "Draft a note", "board": {"repository": "alpha", "cards": expected}})
    );
}

#[tokio::test]
async fn telegram_tool_free_planner_rejects_promotion_and_unsupported_output() {
    let world = World::new().await;
    seed(&world, "a", 1, "Synthetic existing title").await;
    let before = cards(&world).await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let invalid = [
        r#"{"title":"Draft","body":"Text","column":"Ready"}"#.to_owned(),
        r#"{"title":"Draft","body":"Text","card_id":1}"#.to_owned(),
        r#"{"title":"Draft","body":"Text","method":"card.move"}"#.to_owned(),
        r#"{"title":"Draft","body":"Text","tool_calls":[]}"#.to_owned(),
        r#"{"title":"Draft","body":"Text","title":"Other"}"#.to_owned(),
        r#"{"title":"Draft"}"#.to_owned(),
        r#"["Draft","Text"]"#.to_owned(),
        r#"{"title":"Draft","body":"Text\u202E"}"#.to_owned(),
        json!({"title": "A".repeat(121), "body": "Text"}).to_string(),
        json!({"title": "Draft", "body": "A".repeat(1201)}).to_string(),
        format!("{}{VALID}", " ".repeat(8192)),
    ];
    let senders = [CHAT, CHAT + 1, CHAT + 2];
    let updates = (1..=i64::try_from(invalid.len()).unwrap())
        .zip(senders.into_iter().cycle())
        .map(|(id, user)| from(id, user, "/draft Draft a note"))
        .collect::<Vec<_>>();
    let count = updates.len();
    let (planner, _) = fake(invalid.into_iter().map(Response::Json));
    let config = TelegramBot {
        access: TelegramAccess::Users(senders.into_iter().collect()),
        ..adapter()
    };
    let bot = api
        .launch_with_planner(&world, Some(&config), Some(planner))
        .await
        .unwrap();
    api.poll(-32).await.updates(updates).await;
    for sender in senders.into_iter().cycle().take(count) {
        let reply = api.request("sendMessage").await;
        assert_eq!(reply.body["chat_id"], sender);
        assert_eq!(reply.body["text"], draft::UNAVAILABLE);
        reply.send(200, json!({"ok": true})).await;
    }
    api.poll(i64::try_from(count).unwrap() + 1)
        .await
        .stop(bot)
        .await;
    assert_eq!(cards(&world).await, before);
    world.close().await;
}

#[tokio::test]
async fn telegram_tool_free_planner_discards_failed_and_late_results() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let (planner, _) = fake([valid(), Response::Error, Response::Delayed]);
    let bot = api
        .launch_with_planner(&world, Some(&adapter()), Some(planner))
        .await
        .unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, &format!("/draft {}", "a".repeat(1001))),
            message(2, "/draft Draft a note"),
        ])
        .await;
    api.reply("Usage: /draft <idea of up to 1000 characters>.")
        .await;
    let code = preview(&api).await;
    api.poll(3)
        .await
        .updates(vec![
            message(3, "/draft Replace the draft"),
            message(4, &format!("/draft_confirm {code}")),
            message(5, "/draft Try another draft"),
            message(6, "/status"),
        ])
        .await;
    api.reply(draft::UNAVAILABLE).await;
    api.reply(REJECTED).await;
    api.reply(draft::UNAVAILABLE).await;
    api.reply(&format!("Status: 0 recorded items{NO_OBSERVATIONS}"))
        .await;
    api.poll(7).await.stop(bot).await;
    assert_eq!(cards(&world).await, []);
    world.close().await;
}

#[tokio::test]
async fn telegram_tool_free_planner_limits_attempts_per_sender_before_calling_the_adapter() {
    let world = World::new().await;
    seed(&world, "a", 1, "Synthetic hidden title").await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let config = TelegramBot {
        access: TelegramAccess::Users([CHAT, CHAT + 1].into_iter().collect()),
        ..adapter()
    };
    let (planner, mut inputs) = fake((0..5).map(|_| Response::Error).chain([valid()]));
    let bot = api
        .launch_with_planner(&world, Some(&config), Some(planner))
        .await
        .unwrap();
    let mut updates = (1..=6)
        .map(|id| from(id, CHAT, "/draft Sample"))
        .collect::<Vec<_>>();
    updates.push(from(7, CHAT + 1, "/draft --repo alpha Another sender"));
    api.poll(-32).await.updates(updates).await;
    for _ in 0..5 {
        api.reply(draft::UNAVAILABLE).await;
        assert_eq!(inputs.try_recv().unwrap().suggestion, "Sample");
    }
    api.reply("Draft limit reached. Try again in a minute.")
        .await;
    let reply = api.request("sendMessage").await;
    assert_eq!(reply.body["chat_id"], CHAT + 1);
    confirmation(reply.body["text"].as_str().unwrap());
    reply.send(200, json!({"ok": true})).await;
    let input = serde_json::to_value(inputs.try_recv().unwrap()).unwrap();
    assert_eq!(
        input,
        json!({"suggestion": "Another sender", "board": {"repository": "alpha", "cards": [{"id": 1, "state": "ready", "title": null}]}})
    );
    assert!(inputs.try_recv().is_err());
    api.poll(8).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_tool_free_planner_selects_the_builtin_fake_only_when_configured() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let message_text = "/draft --repo alpha Check the note";
    let bot = api.launch(&world, Some(&adapter())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, message_text)])
        .await;
    preview_text(&api, "Check the note", "Check the note").await;
    api.poll(2).await.stop(bot).await;
    let bot = api.launch(&world, Some(&pilot())).await.unwrap();
    api.poll(2)
        .await
        .updates(vec![message(2, message_text)])
        .await;
    preview_text(
        &api,
        "--repo alpha Check the note",
        "--repo alpha Check the note",
    )
    .await;
    api.poll(3).await.stop(bot).await;
    assert_eq!(cards(&world).await, []);
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_draft_saves_the_preview_as_unassigned_backlog() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let config = TelegramBot {
        access: TelegramAccess::Users([CHAT, CHAT + 1].into_iter().collect()),
        draft_include_titles: true,
        ..pilot()
    };
    let bot = api.launch(&world, Some(&config)).await.unwrap();
    let from = |id, chat, text| {
        let mut update = message(id, text);
        update["message"]["chat"]["id"] = json!(chat);
        update["message"]["from"]["id"] = json!(chat);
        update
    };
    api.poll(-32)
        .await
        .updates(vec![
            from(1, CHAT, "/help"),
            from(2, CHAT, "/draft /ready\tC-1\r\n  {\"column\":\"Ready\",\"labels\":[\"urgent\"],\"repo\":\"alpha\"}  "),
        ])
        .await;
    api.reply(&format!("{HELP}{}", draft::HELP)).await;
    let title = "/ready C-1";
    let body = "/ready C-1\n{\"column\":\"Ready\",\"labels\":[\"urgent\"],\"repo\":\"alpha\"}";
    let code = preview_text(&api, title, body).await;
    let command = format!("/draft_confirm {code}");
    let mut tampered = command.clone();
    tampered.pop();
    tampered.push(if code.ends_with('0') { '1' } else { '0' });
    let extra = format!("{command} extra");
    let mut group = from(6, CHAT, command.as_str());
    group["message"]["chat"]["type"] = json!("group");
    let mut stale = from(7, CHAT, command.as_str());
    stale["message"]["date"] = json!(now_s() - MAX_AGE_S - 1);
    api.poll(3)
        .await
        .updates(vec![
            from(3, CHAT + 1, command.as_str()),
            from(4, CHAT, tampered.as_str()),
            from(5, CHAT, extra.as_str()),
            group,
            stale,
        ])
        .await;
    let rejected = api.request("sendMessage").await;
    assert_eq!(rejected.body["chat_id"], CHAT + 1);
    assert_eq!(rejected.body["text"], REJECTED);
    rejected.send(200, json!({"ok": true})).await;
    api.reply(REJECTED).await;
    api.reply(REJECTED).await;
    let next = api.poll(8).await;
    assert_eq!(cards(&world).await, []);

    let approved = from(8, CHAT, command.as_str());
    next.updates(vec![approved.clone()]).await;
    api.reply(CREATED).await;
    api.poll(9)
        .await
        .updates(vec![approved, from(9, CHAT, command.as_str())])
        .await;
    api.reply(REJECTED).await;
    api.poll(10).await.stop(bot).await;
    let saved = cards(&world).await;
    let other = world.state.identities["b"]
        .store
        .reader()
        .cards(None, false)
        .await
        .unwrap();
    let items = reader(&world).item_counts().await.unwrap();
    world.close().await;

    let [card] = saved.as_slice() else {
        panic!("expected one saved draft: {saved:?}");
    };
    assert_eq!(card.title, title);
    assert_eq!(card.body, body);
    assert_eq!(card.column, CardColumn::Backlog);
    assert_eq!(card.repo, "");
    assert_eq!(card.labels, [] as [String; 0]);
    assert_eq!(card.origin, CardOrigin::User);
    assert_eq!(
        card.origin_key,
        Some(format!("telegram-draft:{}", card.key))
    );
    assert_eq!(other, []);
    assert_eq!(items, []);
}

#[tokio::test]
async fn telegram_follow_draft_confirmation_requires_a_preview() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&pilot())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(
            1,
            "/draft_confirm 00000000000000000000000000000000",
        )])
        .await;
    api.reply(REJECTED).await;
    api.poll(2).await.stop(bot).await;
    let saved = cards(&world).await;
    world.close().await;
    assert_eq!(saved, []);
}

#[tokio::test]
async fn telegram_follow_draft_cancel_replace_and_restart_invalidate_codes() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&pilot())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/draft Original"),
            message(2, "/draft Replacement"),
        ])
        .await;
    let original = preview_text(&api, "Original", "Original").await;
    let replacement = preview_text(&api, "Replacement", "Replacement").await;
    assert_ne!(original, replacement);
    api.poll(3)
        .await
        .updates(vec![
            message(3, &format!("/draft_confirm {original}")),
            message(4, "/draft_cancel"),
            message(5, &format!("/draft_confirm {replacement}")),
            message(6, "/draft Before restart"),
        ])
        .await;
    api.reply(REJECTED).await;
    api.reply("Draft canceled.").await;
    api.reply(REJECTED).await;
    let restart = preview_text(&api, "Before restart", "Before restart").await;
    api.poll(7).await.stop(bot).await;

    let bot = api.launch(&world, Some(&pilot())).await.unwrap();
    api.poll(7)
        .await
        .updates(vec![message(7, &format!("/draft_confirm {restart}"))])
        .await;
    api.reply(REJECTED).await;
    api.poll(8).await.stop(bot).await;
    assert_eq!(cards(&world).await, []);
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_draft_rate_limits_local_previews() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&pilot())).await.unwrap();
    api.poll(-32)
        .await
        .updates((1..=6).map(|id| message(id, "/draft Sample")).collect())
        .await;
    for _ in 0..4 {
        preview_text(&api, "Sample", "Sample").await;
    }
    let code = preview_text(&api, "Sample", "Sample").await;
    api.reply("Draft limit reached. Try again in a minute.")
        .await;
    api.poll(7)
        .await
        .updates(vec![message(7, &format!("/draft_confirm {code}"))])
        .await;
    api.reply(REJECTED).await;
    api.poll(8).await.stop(bot).await;
    assert_eq!(cards(&world).await, []);
    world.close().await;
}
