//! Delivery and usage charts through a synthetic Bot API and isolated databases.

use bosun_core::{Ctx, Event, Exit, Item, RunResult, UserCommand, step};
use bosun_store::{CardActor, CardColumn, CardOrigin, NewCard};

use super::*;

const DAY: i64 = 86_400_000;
const FORMAT_ERROR: &str = "Bad Request: IMAGE_PROCESS_FAILED";

fn completion(
    repo: (&str, &str),
    card: u64,
    started: i64,
    finished: i64,
    manual: bool,
) -> Vec<Write> {
    let id = ItemId::new(crate::board::item_id(repo.0, card));
    let mut writes = vec![Write::Item(NewItem {
        item: id.clone(),
        name: repo.0.to_owned(),
        repo: repo.1.to_owned(),
        card_key: Some(card.to_string()),
        at_ms: started,
    })];
    let mut item = Item::new(id);
    let mut apply = |event, at_ms| {
        let stepped = step(&item, &event, &Ctx::at(at_ms)).unwrap();
        item = stepped.item.clone();
        writes.push(Write::Transition { stepped, at_ms });
    };
    apply(Event::Claim, started);
    apply(Event::ClaimConfirmed, started);
    if manual {
        apply(Event::User(UserCommand::ManualDone), finished);
        return writes;
    }
    apply(
        Event::Exited {
            attempt: 1,
            spawn: 1,
            exit: Exit::Ok,
            text: String::new(),
        },
        finished,
    );
    apply(
        Event::Preconditions {
            attempt: 1,
            passed: true,
        },
        finished,
    );
    apply(
        Event::Verdict {
            attempt: 1,
            run: 1,
            result: RunResult::Pass,
        },
        finished,
    );
    apply(Event::Landed, finished);
    writes
}

fn imported_done(at_ms: i64) -> Write {
    Write::CardCreated(NewCard {
        key: "imported-done".to_owned(),
        id: Some(99),
        repo: "alpha".to_owned(),
        title: "Historical completion".to_owned(),
        body: String::new(),
        column: CardColumn::Done,
        labels: vec![],
        origin: CardOrigin::Import,
        origin_key: Some("synthetic-import".to_owned()),
        actor: CardActor::Import,
        at_ms,
    })
}

fn scoped_usage(id: u64, at_ms: i64, input: u64, key: &str, provider: &str) -> Vec<Write> {
    let mut writes = chart_sample(id, at_ms, input, 0);
    for write in &mut writes {
        match write {
            Write::SourceFile(file) => file.provider = provider.to_owned(),
            Write::Message { message, .. } => {
                message.cwd = key.to_owned();
                message.provider = provider.to_owned();
            }
            _ => unreachable!(),
        }
    }
    writes
}

async fn seed_scoped_chart_data(world: &World) {
    let a = world.state.identities["a"].repos.snapshot();
    let b = world.state.identities["b"].repos.snapshot();
    let key = |name: &str| {
        a.list
            .iter()
            .chain(&b.list)
            .find(|(repo, _)| repo == name)
            .unwrap()
            .1
            .key
            .as_str()
    };
    let now = crate::overview::now_ms();
    let mut writes = completion(
        ("alpha", key("alpha")),
        1,
        now - 9 * DAY,
        now - 2 * DAY,
        false,
    );
    writes.extend(completion(
        ("spare", key("spare")),
        2,
        now - 4 * DAY,
        now - 3 * DAY,
        false,
    ));
    writes.extend(completion(
        ("alpha", key("alpha")),
        3,
        now - 9 * DAY,
        now - 8 * DAY,
        false,
    ));
    writes.extend(completion(
        ("alpha", key("alpha")),
        4,
        now - 3 * DAY,
        now - 2 * DAY,
        true,
    ));
    writes.push(imported_done(now - DAY));
    writes.extend(scoped_usage(1, now - 1000, 100, key("alpha"), "claude"));
    writes.extend(scoped_usage(2, now - 1000, 11, key("alpha"), "codex"));
    writes.extend(scoped_usage(3, now - 1000, 7_000, key("spare"), "claude"));
    writes.extend((4..84).flat_map(|id| {
        scoped_usage(
            id,
            now - 1000,
            1,
            key("alpha"),
            &format!("synthetic-provider-{id}"),
        )
    }));
    world.state.identities["a"]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
    world.state.identities["b"]
        .store
        .writer()
        .write(completion(
            ("beta", key("beta")),
            1,
            now - DAY,
            now - 1000,
            false,
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn telegram_follow_chart_scopes_weekly_delivery_and_usage() {
    let world = World::with(&[("a", &["alpha", "spare"]), ("b", &["beta"])]).await;
    seed_scoped_chart_data(&world).await;
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![
            message(1, "/chart 7d alpha"),
            message(2, "/chart 7d"),
            message(3, "/chart 1h alpha"),
            message(4, "/chart 7d beta"),
            message(5, "/chart 7d Alpha"),
            message(6, "/chart 7d alpha extra"),
        ])
        .await;
    let selected = api.photo().await;
    assert_eq!(
        selected.body.caption,
        "Delivery (last 7 days, alpha): 1 completed, 0 retried.\n\
         Median phase times (ms): queue unknown, agent unknown, checks unknown.\n\
         Recorded raw tokens by provider: Claude 100, Codex 11, Other 80. Local coverage may be incomplete."
    );
    assert_eq!(selected.body.bar_heights(128, 696, 168), [86]);
    assert!(selected.body.caption.chars().count() < 300);
    selected.send(200, json!({"ok": true})).await;

    let all = api.photo().await;
    assert!(all.body.caption.contains("2 completed, 0 retried."));
    assert!(
        all.body
            .caption
            .contains("Claude 7100, Codex 11, Other 80.")
    );
    assert_eq!(all.body.bar_heights(128, 696, 168), [86, 86]);
    all.send(200, json!({"ok": true})).await;

    let usage = api.photo().await;
    assert!(
        usage
            .body
            .caption
            .starts_with("Recorded usage (last hour, alpha): 82 messages, 191 raw tokens.")
    );
    assert_eq!(usage.body.heights(), [152]);
    usage.send(200, json!({"ok": true})).await;

    for _ in 0..2 {
        api.reply("Unknown repository. Use its exact configured name.")
            .await;
    }
    api.reply(CHART_HELP).await;
    api.poll(7).await.stop(bot).await;
    world.close().await;
}

#[cfg(feature = "web")]
#[tokio::test]
async fn telegram_follow_chart_preserves_unknowns_in_the_dashboard_bins() {
    use bosun_api::DeliveryBucket;
    use bosun_store::{AttemptTiming, StepSum};

    const BOUNDARY: i64 = 20_000 * DAY;
    const TO: i64 = BOUNDARY + DAY + 1;
    const FROM: i64 = TO - 7 * DAY;
    let world = World::new().await;
    let repos = world.state.identities["a"].repos.snapshot();
    let key = repos.list[0].1.key.as_str();
    let alpha = ("alpha", key);
    let mut writes = completion(alpha, 1, FROM - DAY, BOUNDARY, false);
    writes.extend(completion(alpha, 2, BOUNDARY - 1, BOUNDARY + 1, false));
    writes.extend(completion(alpha, 3, FROM - DAY, FROM - 1, false));
    writes.extend(completion(alpha, 4, BOUNDARY - 1, BOUNDARY + 1, true));
    writes.push(imported_done(BOUNDARY));
    writes.push(Write::AttemptTiming(AttemptTiming {
        item: ItemId::new(crate::board::item_id("alpha", 2)),
        attempt: 1,
        total_ms: 1250,
        steps: [("session", 1250), ("verdict", 0)]
            .map(|(step, elapsed_ms)| StepSum {
                step: step.to_owned(),
                nested: false,
                spans: 1,
                elapsed_ms,
                git: 0,
            })
            .into(),
        at_ms: BOUNDARY + 1,
    }));
    let store = &world.state.identities["a"].store;
    store.writer().write(writes).await.unwrap();
    let web = crate::web::read(
        &world.state,
        "reflect.get",
        json!({
            "identity": "a", "repo": "alpha", "from_ms": FROM, "to_ms": TO,
        }),
    )
    .await
    .unwrap();
    let bins: Vec<DeliveryBucket> =
        serde_json::from_value(web["delivery_buckets"].clone()).unwrap();
    assert_eq!(bins.len(), 8);
    assert_eq!(bins.iter().map(|b| b.delivery.completed).sum::<usize>(), 2);
    let day = bins.iter().find(|b| b.from_ms == BOUNDARY).unwrap();
    assert_eq!(day.to_ms, BOUNDARY + DAY);
    assert_eq!(day.delivery.completed, 2);
    assert_eq!(day.delivery.queue_ms.median, None);
    assert_eq!(day.delivery.queue_ms.samples, 0);
    assert_eq!(day.delivery.agent_ms.median, Some(1250));
    assert_eq!(day.delivery.agent_ms.samples, 1);
    assert_eq!(day.delivery.checks_ms.median, Some(0));

    let Reply::Chart { caption, webp } =
        chart::delivery_answer(store.reader(), Some(alpha), FROM, TO).await
    else {
        panic!("expected a delivery chart");
    };
    assert_eq!(
        caption,
        "Delivery (last 7 days, alpha): 2 completed, 0 retried.\n\
         Median phase times (ms): queue unknown, agent 1250, checks 0.\nProvider usage unavailable."
    );
    assert_eq!(webp.as_ref(), chart::render_delivery(&bins).unwrap());
    let Reply::Text(summary) =
        chart::delivery_answer(store.reader(), Some(alpha), TO, TO + 7 * DAY).await
    else {
        panic!("expected a summary for a week without completions");
    };
    assert_eq!(
        summary,
        "Delivery (last 7 days, alpha): no successful completions.\nProvider usage unavailable."
    );
    world.close().await;
}

#[tokio::test]
async fn telegram_follow_chart_falls_back_only_after_a_confirmed_format_rejection() {
    let world = World::new().await;
    let now = crate::overview::now_ms();
    world.state.identities["a"]
        .store
        .writer()
        .write(chart_sample(1, now, 12, 4))
        .await
        .unwrap();
    add_channel(&world).await;
    let api = FakeApi::new().await;
    let bot = api.launch(&world, Some(&config())).await.unwrap();
    api.poll(-32)
        .await
        .updates(vec![message(1, "/chart 1h")])
        .await;

    let photo = api.photo().await;
    let summary = photo.body.caption.clone();
    photo
        .send(
            400,
            json!({"ok": false, "error_code": 400, "description": FORMAT_ERROR}),
        )
        .await;
    api.reply(&summary).await;

    api.poll(2)
        .await
        .updates(vec![message(2, "/chart 1h")])
        .await;
    api.photo().await.send(400, json!({
        "ok": false, "error_code": 400, "description": format!("{FORMAT_ERROR}: {}", token()),
    })).await;
    api.poll(3)
        .await
        .updates(vec![message(3, "/chart 1h")])
        .await;
    // Hold the response open until the real client timeout. The upload may have been accepted.
    let mut socket = api.photo().await.stream;
    assert_eq!(
        tokio::time::timeout(bosun_notify::SEND_TIMEOUT + DEADLINE, socket.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    api.poll(4).await.stop(bot).await;
    world.close().await;
}
