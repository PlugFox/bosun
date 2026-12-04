//! Delivery cohorts through reflect and the loopback Bot API.

use bosun_core::{Ctx, Event, Exit, Item, RunResult, SpawnMode, UserCommand, step};
use bosun_store::{RunStart, VerdictEnd, VerdictStart};

use super::menu_tests::{accepted, buttons, callback, delivered, menu_reply};
use super::*;
use crate::overview::now_ms;

const DAY: i64 = 86_400_000;
const WEEK: &str = "Delivery report (last 7 days, alpha)\n\
    First-pass: 1/3 observed first verdicts (33%).\n\
    Verified Done: 2.\nSampled cost coverage: 1/2 (median 100 EQV/card).";
const MONTH: &str = "Delivery report (last 30 days, alpha)\n\
    First-pass: 2/4 observed first verdicts (50%).\n\
    Verified Done: 3.\nSampled cost coverage: 1/3 (median 100 EQV/card).";

struct Card {
    item: Item,
    writes: Vec<Write>,
}

impl Card {
    fn new(repo: &str, key: &str, card: u64, at_ms: i64) -> Self {
        let id = ItemId::new(crate::board::item_id(repo, card));
        Self {
            item: Item::new(id.clone()),
            writes: vec![Write::Item(NewItem {
                item: id,
                name: repo.to_owned(),
                repo: key.to_owned(),
                card_key: Some(card.to_string()),
                at_ms,
            })],
        }
    }

    fn apply(&mut self, event: &Event, at_ms: i64) {
        let mut ctx = Ctx::at(at_ms);
        ctx.rules.max_attempts = 1;
        let stepped = step(&self.item, event, &ctx).unwrap();
        self.item = stepped.item.clone();
        self.writes.push(Write::Transition { stepped, at_ms });
    }

    fn run(&mut self, at_ms: i64, session: &str, preset: &str, results: &[RunResult]) {
        self.apply(&Event::Claim, at_ms - 1);
        self.apply(&Event::ClaimConfirmed, at_ms);
        let current = self.item.attempt.as_ref().unwrap();
        let (attempt, spawn) = (current.number, current.spawn);
        let item = self.item.id.clone();
        self.writes.push(Write::Run(RunStart {
            item: item.clone(),
            attempt,
            spawn,
            mode: SpawnMode::Fresh,
            provider: "claude".to_owned(),
            session_key: session.to_owned(),
            started_ms: at_ms,
            start_sha: None,
            effort: None,
            preset: Some(preset.to_owned()),
        }));
        self.apply(
            &Event::Exited {
                attempt,
                spawn,
                exit: Exit::Ok,
                text: String::new(),
            },
            at_ms + 10,
        );
        self.apply(
            &Event::Preconditions {
                attempt,
                passed: true,
            },
            at_ms + 20,
        );
        for (index, &result) in results.iter().enumerate() {
            let run = self.item.attempt.as_ref().unwrap().run;
            let started_ms = at_ms + 30 + i64::try_from(index).unwrap() * 10;
            let ended_ms = started_ms + 1;
            self.writes.push(Write::VerdictStarted(VerdictStart {
                item: item.clone(),
                attempt,
                run,
                command: "fixture-check".to_owned(),
                pid: 1,
                pid_started_ms: started_ms,
                started_ms,
            }));
            self.writes.push(Write::VerdictEnded(VerdictEnd {
                item: item.clone(),
                attempt,
                run,
                result,
                ended_ms,
                exit_code: None,
                duration_ms: 1,
                verdict_line: None,
                tail: None,
            }));
            self.apply(
                &Event::Verdict {
                    attempt,
                    run,
                    result,
                },
                ended_ms,
            );
            if result == RunResult::Pass {
                self.apply(&Event::Landed, ended_ms + 1);
            }
        }
    }
}

async fn seed_delivery(world: &World, now: i64) {
    use RunResult::{Fail, Pass};

    let served = &world.state.identities["a"];
    let snapshot = served.repos.snapshot();
    let mut writes = Vec::new();
    for (id, name, age, session, results) in [
        (1, "alpha", 1, "billed", &[Pass][..]),
        (2, "alpha", 2, "first", &[Fail, Fail][..]),
        (3, "alpha", 3, "still-failing", &[Fail, Fail][..]),
        (4, "alpha", 12, "older", &[Pass][..]),
        (5, "spare", 1, "other-repo", &[Pass][..]),
        (6, "alpha", 40, "outside-window", &[Pass][..]),
    ] {
        let key = &snapshot
            .list
            .iter()
            .find(|(repo, _)| repo == name)
            .unwrap()
            .1
            .key;
        let at_ms = now - age * DAY;
        let mut card = Card::new(name, key, id, at_ms - 1);
        card.run(at_ms, session, "economy", results);
        if id == 2 {
            card.apply(&Event::User(UserCommand::Requeue), at_ms + 100);
            card.run(at_ms + 200, "retry", "alternate", &[Pass]);
        }
        writes.extend(card.writes);
    }
    writes.extend(crate::view_tests::message(
        1,
        "billed",
        now - DAY + 1,
        100,
        0,
    ));
    served.store.writer().write(writes).await.unwrap();
}

#[tokio::test]
async fn telegram_delivery_report_matches_reflect_and_sends_inline_webp() {
    let world = World::with(&[("a", &["alpha", "spare"])]).await;
    let now = now_ms();
    seed_delivery(&world, now).await;
    for (days, verdicts, passed, done) in [(7, 3, 1, 2), (30, 4, 2, 3)] {
        let reflect = world
            .ok(
                "reflect.get",
                json!({
                    "identity": "a", "repo": "alpha", "from_ms": now - days * DAY, "to_ms": now,
                }),
            )
            .await;
        assert_eq!(reflect["repo"]["name"], "alpha");
        let delivery = &reflect["delivery"];
        assert_eq!(
            delivery["first_verdicts"],
            json!({"total": verdicts, "passed": passed})
        );
        assert_eq!(delivery["completed"], done);
        assert_eq!(delivery["retried"], 1);
        assert_eq!(
            delivery["eqv_per_completed_card"],
            json!({"samples": 1, "median": 100, "total": 100})
        );
        let mixed = reflect["delivery_groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["profile"]["type"] == "mixed")
            .unwrap();
        assert_eq!(mixed["completed"], 1);
        assert_eq!(
            mixed["eqv_per_completed_card"],
            json!({"samples": 0, "median": null, "total": null})
        );
    }

    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/delivery 7d alpha"),
            message(2, "/menu alpha"),
        ])
        .await;
    let week = api.photo().await;
    assert_eq!(week.body.caption, WEEK);
    assert_eq!(week.body.bar_heights(24, 696, 166), [24]);
    assert_eq!(week.body.bar_heights(24, 696, 252), [24]);
    week.send(200, json!({"ok": true})).await;

    let opened = menu_reply(&api, CHAT).await;
    let handle = buttons(&opened.body)["Delivery 30d"].clone();
    delivered(opened, CHAT).await;
    api.poll(3)
        .await
        .updates(vec![callback(3, CHAT, SENDER, &handle)])
        .await;
    accepted(&api, 3, None).await;
    let month = api.photo().await;
    assert_eq!(month.body.caption, MONTH);
    assert_eq!(month.body.bar_heights(24, 696, 166), [24]);
    month
        .send(
            400,
            json!({
                "ok": false, "error_code": 400, "description": "Bad Request: IMAGE_PROCESS_FAILED",
            }),
        )
        .await;
    api.reply(MONTH).await;
    api.poll(4).await.stop(bot).await;
    world.close().await;
}

#[tokio::test]
async fn telegram_delivery_report_falls_back_and_rejects_out_of_scope_requests() {
    let world = World::new().await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let mut config = config();
    config.access = TelegramAccess::Users([CHAT, SENDER].into_iter().collect());
    let bot = api.launch(&world, Some(&config)).await.unwrap();
    let update = |id, chat, sender, text| {
        let mut update = message(id, text);
        update["message"]["chat"]["id"] = json!(chat);
        update["message"]["from"]["id"] = json!(sender);
        update
    };
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/delivery 7d alpha"),
            update(2, CHAT + 2, CHAT + 2, "/delivery 7d alpha"),
            update(3, CHAT, CHAT, "/delivery 30d beta"),
            update(4, CHAT, CHAT, "/delivery 7d alpha extra"),
            update(5, CHAT, CHAT, "/menu beta"),
        ])
        .await;
    let unknown = "Unknown repository. Use its exact configured name.";
    api.reply(unknown).await;
    api.reply("Usage: /delivery 7d|30d [repo].").await;
    let opened = menu_reply(&api, CHAT).await;
    let handle = buttons(&opened.body)["Delivery 7d"].clone();
    delivered(opened, CHAT).await;

    api.poll(6)
        .await
        .updates(vec![
            callback(6, CHAT, SENDER, &handle),
            callback(7, SENDER, SENDER, &handle),
            callback(8, CHAT, CHAT, &handle),
            update(9, CHAT, CHAT, "/delivery 7d"),
        ])
        .await;
    accepted(&api, 7, Some(menu::DISMISSED)).await;
    accepted(&api, 8, None).await;
    api.reply(unknown).await;
    api.reply(
        "Delivery report (last 7 days, alpha)\n\
        First-pass: unavailable (0 observed first verdicts).\n\
        Verified Done: 0.\nSampled cost coverage: 0/0 (median unavailable).",
    )
    .await;
    let pending = api.poll(10).await;
    assert_eq!(bot.query_count.load(Ordering::SeqCst), 3);
    pending.stop(bot).await;
    world.close().await;
}
