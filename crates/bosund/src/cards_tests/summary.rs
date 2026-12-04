//! The compact card read through the local RPC on a synthetic imported board.

use std::time::{Duration, Instant};

use bosun_core::{Exit, RunResult};
use bosun_store::{CardEventKind, CardEventRow, VerdictEnd, VerdictStart};

use super::page::{image, link_issue};
use super::*;
use crate::blockers::ReadyPoll;

async fn record_verdict(world: &World, card: u64) {
    let item = ItemId::new(item_id("alpha", card));
    let mut writes = vec![Write::Item(NewItem {
        item: item.clone(),
        name: "alpha".to_owned(),
        repo: world.config().repos["alpha"].key.clone(),
        card_key: Some(card.to_string()),
        at_ms: AT,
    })];
    let mut state = Item::new(item.clone());
    for event in [
        Event::Claim,
        Event::ClaimConfirmed,
        Event::Exited {
            attempt: 1,
            spawn: 1,
            exit: Exit::Ok,
            text: String::new(),
        },
        Event::Preconditions {
            attempt: 1,
            passed: true,
        },
        Event::Verdict {
            attempt: 1,
            run: 1,
            result: RunResult::Pass,
        },
        Event::Landed,
    ] {
        let stepped = step(&state, &event, &Ctx::at(AT)).unwrap();
        state = stepped.item.clone();
        writes.push(Write::Transition { stepped, at_ms: AT });
    }
    for (run, result) in [(1, RunResult::Fail), (2, RunResult::Pass)] {
        writes.push(Write::VerdictStarted(VerdictStart {
            item: item.clone(),
            attempt: 1,
            run,
            command: "synthetic command".to_owned(),
            pid: 42,
            pid_started_ms: AT,
            started_ms: AT,
        }));
        writes.push(Write::VerdictEnded(VerdictEnd {
            item: item.clone(),
            attempt: 1,
            run,
            result,
            exit_code: None,
            duration_ms: 1,
            verdict_line: None,
            tail: Some("synthetic diagnostics".to_owned()),
            ended_ms: AT + i64::from(run),
        }));
    }
    writes.push(Write::VerdictStarted(VerdictStart {
        item,
        attempt: 1,
        run: 3,
        command: "synthetic command".to_owned(),
        pid: 42,
        pid_started_ms: AT,
        started_ms: AT,
    }));
    store(world).writer().write(writes).await.unwrap();
}

#[tokio::test]
async fn board_card_summary_bounds_and_scopes_an_imported_card() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    let ids = [9, 11, 8, 2, 7, 4, 5, 3, 6, 12, 13, 14];
    let mut writes: Vec<_> = (1..=600)
        .filter(|&id| id != 8 && id != 422)
        .map(|id| {
            let repo = if id == 11 { "gamma" } else { "alpha" };
            let mut row = image(
                id,
                i64::try_from(id).unwrap(),
                repo,
                CardColumn::Done,
                "Synthetic dependency",
            );
            if id == 9 {
                row.card.archived_ms = Some(AT);
            }
            Write::CardRestored(row)
        })
        .collect();
    let mut target = image(422, 422, "alpha", CardColumn::Done, "Exact imported card");
    target.card.body = format!(
        "{}\n\n```bosun\nverdict = 'true'\nblocked-by = {ids:?}\n```\n",
        "Synthetic card body. ".repeat(24_000)
    );
    target.events = (1..=300)
        .map(|id| CardEventRow {
            id,
            card_id: 422,
            kind: CardEventKind::Edited,
            actor: CardActor::User,
            detail_json: json!({"synthetic": "edit details"}).to_string(),
            at_ms: AT,
        })
        .collect();
    writes.push(Write::CardRestored(target));
    writes.push(Write::CardCommented {
        card: 422,
        author: "synthetic author".to_owned(),
        key: None,
        body: "synthetic comment".to_owned(),
        upsert: false,
        actor: CardActor::User,
        at_ms: AT,
    });
    store(&world).writer().write(writes).await.unwrap();
    world.state.identities["b"]
        .store
        .writer()
        .write(vec![Write::CardRestored(image(
            8,
            8,
            "beta",
            CardColumn::Verify,
            "Other identity dependency",
        ))])
        .await
        .unwrap();
    record_verdict(&world, 422).await;
    let issue = link_issue(&world, [422, 9]).await;

    let summary = world
        .ok(
            "card.summary",
            json!({"identity": "a", "repo": "alpha", "card": 422}),
        )
        .await;
    let expected_dependencies: Vec<_> = ids[..10]
        .iter()
        .map(|&card| match card {
            8 | 11 => json!({"card": card}),
            _ => json!({"card": card, "column": "Done", "archived": card == 9}),
        })
        .collect();
    assert_eq!(
        summary,
        json!({
            "card": 422, "repo": "alpha", "title": "Exact imported card", "column": "Done",
            "last_verdict": {"attempt": 1, "result": "pass"},
            "dependencies": expected_dependencies, "dependencies_truncated": true
        })
    );
    for scope in [
        json!({"identity": "a", "repo": "gamma", "card": 422}),
        json!({"identity": "b", "card": 422}),
        json!({"identity": "a", "card": 8}),
    ] {
        assert_eq!(
            world.call("card.summary", scope).await.unwrap_err()["code"],
            code::NOT_FOUND
        );
    }
    let full = show(&world, 422).await;
    assert!(full["body"].as_str().unwrap().len() > 500_000);
    assert!(full["history"].as_array().unwrap().len() >= 300);
    assert_eq!(full["blocked_by"], json!(ids));
    assert_eq!(full["issue"], issue);
    assert_eq!(full["run"]["last_verdict"]["result"], "running");
    world.close().await;
}

#[tokio::test]
async fn board_card_summary_uses_only_a_live_poll_for_the_exact_ready_card() {
    let world = world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let sibling = new_card(&world, Some("alpha"), VALID_BODY).await;
    for id in [card, sibling] {
        set_column(&world, id, CardColumn::Ready).await;
    }
    let ready_wait = async |id| {
        world
            .ok("card.summary", json!({"identity": "a", "card": id}))
            .await["ready_wait"]
            .clone()
    };
    assert_eq!(ready_wait(card).await, json!({"reason": "unavailable"}));

    let revision = store(&world)
        .reader()
        .ready_board_revision("alpha")
        .await
        .unwrap();
    let mut poll = ReadyPoll {
        config: world.state.identities["a"].config_snapshot(),
        control_revision: world.state.control.revision(),
        board_revision: Some(revision),
        expires: Instant::now() + Duration::from_secs(30),
        candidate: None,
        dependencies: vec![card],
    };
    world.state.blockers.set_ready("alpha", Some(poll.clone()));
    let observed = ready_wait(card).await;
    assert_eq!(observed["reason"], "dependencies");
    assert!((1..=30_000).contains(&observed["valid_for_ms"].as_u64().unwrap()));
    assert_eq!(ready_wait(sibling).await, json!({"reason": "unavailable"}));

    // Edit a different card on the same board. The previously observed plan is no longer valid.
    set_column(&world, sibling, CardColumn::Done).await;
    assert_eq!(ready_wait(card).await, json!({"reason": "stale"}));
    poll.board_revision = Some(
        store(&world)
            .reader()
            .ready_board_revision("alpha")
            .await
            .unwrap(),
    );
    poll.expires = Instant::now();
    world.state.blockers.set_ready("alpha", Some(poll));
    assert_eq!(ready_wait(card).await, json!({"reason": "stale"}));
    world.close().await;
}
