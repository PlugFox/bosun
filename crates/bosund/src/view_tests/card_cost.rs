//! The Heat reads over a frozen delivery cohort.

use bosun_core::{Exit, Outcome, RunResult, UserCommand};
use bosun_store::{VerdictEnd, VerdictStart};

use super::*;

const FROM: i64 = 1_700_000_000_000;
const TO: i64 = FROM + 20_000;
const ONE: &str = "## Acceptance\n\n- [ ] First";
const TWO: &str = "## Acceptance\n\n- [ ] First\n  - [ ] Nested\n- [ ] Second";

fn cost_snapshot(id: &ItemId, at_ms: i64, body: &str) -> Write {
    Write::Snapshot(Snapshot {
        item: id.clone(),
        key: format!("{id}/{at_ms}"),
        taken_ms: at_ms,
        hash: format!("fixture-{at_ms}"),
        body: body.to_owned(),
        contract_json: "{}".to_owned(),
        comments_json: "[]".to_owned(),
        config_hash: None,
        policy_hash: None,
        base_sha: None,
        branch: None,
        base_refs_json: None,
        base_stash_json: None,
    })
}

fn cost_card(
    world: &World,
    repo: &str,
    card: u64,
    snapshots: &[&str],
    outcome: Option<Outcome>,
) -> Vec<Write> {
    let id = ItemId::new(crate::board::item_id(repo, card));
    let mut writes = vec![Write::Item(NewItem {
        item: id.clone(),
        name: repo.to_owned(),
        repo: world.config().repos[repo].key.clone(),
        card_key: Some(card.to_string()),
        at_ms: FROM - 100,
    })];
    let mut item = Item::new(id.clone());
    let mut advance = |writes: &mut Vec<Write>, event: Event, at_ms| {
        let stepped = step(&item, &event, &Ctx::at(at_ms)).unwrap();
        item = stepped.item.clone();
        writes.push(Write::Transition { stepped, at_ms });
    };
    advance(&mut writes, Event::Claim, FROM - 100);
    for (index, body) in snapshots.iter().enumerate() {
        let attempt = u32::try_from(index + 1).unwrap();
        let at_ms = FROM - 90 + i64::from(attempt) * 20;
        if index != 0 {
            advance(&mut writes, Event::User(UserCommand::Restart), at_ms - 1);
        }
        writes.push(cost_snapshot(&id, at_ms, body));
        advance(&mut writes, Event::ClaimConfirmed, at_ms);
        let session = format!("card-{card}-attempt-{attempt}");
        let run = RunStart {
            item: id.clone(),
            attempt,
            spawn: attempt,
            mode: SpawnMode::Fresh,
            provider: "claude".to_owned(),
            session_key: format!("assigned-{session}"),
            started_ms: at_ms,
            start_sha: None,
            effort: None,
            preset: None,
        };
        writes.push(Write::Run(run.clone()));
        writes.push(Write::RunProviderSession {
            item: id.clone(),
            attempt,
            spawn: attempt,
            provider_session: session.clone(),
        });
        if index + 1 == snapshots.len() {
            writes.push(Write::Run(RunStart {
                spawn: attempt + 1,
                mode: SpawnMode::Resume,
                session_key: session,
                started_ms: at_ms + 2,
                ..run
            }));
        }
    }
    match outcome {
        Some(Outcome::Pass) => {}
        Some(Outcome::UserClosed) => {
            advance(&mut writes, Event::User(UserCommand::ManualDone), FROM + 11);
            return writes;
        }
        None => return writes,
        _ => unreachable!("the fixtures use pass or manual closure"),
    }
    let attempt = u32::try_from(snapshots.len()).unwrap();
    for event in [
        Event::Exited {
            attempt,
            spawn: attempt,
            exit: Exit::Ok,
            text: String::new(),
        },
        Event::Preconditions {
            attempt,
            passed: true,
        },
        Event::Verdict {
            attempt,
            run: 1,
            result: RunResult::Pass,
        },
        Event::Landed,
    ] {
        advance(&mut writes, event, FROM + 10);
    }
    writes
}

async fn heat_cost_rows(world: &World, params: &Value) -> Vec<Value> {
    world.ok("heat.metrics", params.clone()).await["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"] == "eqv_per_acceptance_item")
        .cloned()
        .collect()
}

#[tokio::test]
async fn card_cost_scope_delivery_uses_the_accepted_snapshot_and_eligible_transcripts() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("other", "a"), ("beta", "b")]).await;
    seed_delivery_cohort(&world).await;
    let writer = world.state.identities["a"].store.writer();
    let params = json!({"identity": "a", "repo": "alpha", "from_ms": FROM, "to_ms": TO});
    assert_eq!(heat_cost_rows(&world, &params).await, Vec::<Value>::new());
    let mut accepted = message(104, "card-1-attempt-2", FROM, 420, 200);
    for (unread_bytes, unbilled_lines) in [(100, 0), (0, 1)] {
        let mut incomplete = accepted.clone();
        let Write::SourceFile(file) = &mut incomplete[0] else {
            unreachable!()
        };
        file.size += unread_bytes;
        file.unbilled_lines = Some(unbilled_lines);
        writer.write(incomplete).await.unwrap();
        assert_eq!(heat_cost_rows(&world, &params).await, Vec::<Value>::new());
    }

    let mut subagent = message(105, "card-1-attempt-2", FROM + 10, 70, 0);
    let Write::Message { message: agent, .. } = &mut subagent[1] else {
        unreachable!()
    };
    agent.origin.window.agent_id = Some("fixture-agent".to_owned());
    agent.usage.tokens.output = 20;
    accepted.extend(subagent);
    writer.write(accepted.clone()).await.unwrap();
    let measured = heat_cost_rows(&world, &params).await;
    assert_eq!(measured.len(), 1);
    assert_eq!(measured[0]["value"], 800);
    assert_eq!(measured[0]["sample"], 1);
    assert_eq!(measured[0]["total"], 800);
    assert_eq!(measured[0]["provider"], "claude");

    let reflect = world.ok("reflect.get", params.clone()).await;
    assert_eq!(reflect["delivery"]["completed"], 2);
    assert_eq!(
        reflect["delivery"]["first_verdicts"],
        json!({"total": 2, "passed": 2})
    );
    assert_eq!(
        reflect["delivery"]["eqv_per_completed_card"],
        json!({"median": 1299, "total": 2599, "samples": 2})
    );

    writer
        .write(vec![
            Write::CardEdited {
                card: 1,
                title: None,
                body: Some(ONE.to_owned()),
                labels: None,
                repo: None,
                actor: CardActor::User,
                at_ms: FROM + 20,
            },
            cost_snapshot(
                &ItemId::new(crate::board::item_id("alpha", 1)),
                FROM + 20,
                ONE,
            ),
        ])
        .await
        .unwrap();
    writer.write(accepted).await.unwrap();
    assert_eq!(heat_cost_rows(&world, &params).await, measured);

    let mut other_repo = params.clone();
    other_repo["repo"] = json!("other");
    let other = heat_cost_rows(&world, &other_repo).await;
    assert_eq!(other.len(), 1);
    assert_eq!(other[0]["value"], 250);
    let mut other_identity = params.clone();
    other_identity["identity"] = json!("b");
    other_identity["repo"] = json!("beta");
    let mut beta = cost_card(&world, "beta", 1, &[ONE], Some(Outcome::Pass));
    beta.extend(message(101, "card-1-attempt-1", FROM, 4242, 0));
    world.state.identities["b"]
        .store
        .writer()
        .write(beta)
        .await
        .unwrap();
    let beta = heat_cost_rows(&world, &other_identity).await;
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0]["value"], 4242);
    assert_eq!(heat_cost_rows(&world, &params).await, measured);
}

#[tokio::test]
async fn card_cost_scope_context_peak_keeps_identities_separate() {
    let world = World::with_queue("", true).await;
    for (identity, repo, growth) in [("a", "alpha", 200), ("b", "beta", 800)] {
        let mut writes = message(110, "shared", FROM, 100, 0);
        writes.extend(message(111, "shared", FROM + 1, growth, 20));
        for write in &mut writes {
            if let Write::Message { message, .. } = write {
                message.cwd.clone_from(&world.config().repos[repo].key);
            }
        }
        world.state.identities[identity]
            .store
            .writer()
            .write(writes)
            .await
            .unwrap();
        let result = world
            .ok(
                "heat.metrics",
                json!({
                    "identity": identity, "repo": repo, "from_ms": FROM, "to_ms": TO
                }),
            )
            .await;
        let peaks: Vec<_> = result["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["id"] == "context_peak")
            .collect();
        assert_eq!(peaks.len(), 1);
        assert_eq!(peaks[0]["value"], growth + 20);
        assert_eq!(peaks[0]["sample"], 1);
        assert_eq!(peaks[0]["provider"], "claude");
        assert_eq!(peaks[0]["repo"]["name"], repo);
    }
}

async fn seed_delivery_cohort(world: &World) {
    let mut initial = vec![Write::CardCreated(NewCard {
        key: "cost-card".to_owned(),
        id: Some(1),
        repo: "alpha".to_owned(),
        title: "Cost sample".to_owned(),
        body: TWO.to_owned(),
        column: CardColumn::Done,
        labels: vec![],
        origin: CardOrigin::User,
        origin_key: None,
        actor: CardActor::User,
        at_ms: FROM - 100,
    })];
    initial.extend(cost_card(
        world,
        "alpha",
        1,
        &[ONE, TWO],
        Some(Outcome::Pass),
    ));
    initial.extend(cost_card(
        world,
        "alpha",
        2,
        &["## Acceptance\n\nNo checklist."],
        Some(Outcome::Pass),
    ));
    initial.extend(cost_card(
        world,
        "alpha",
        3,
        &[ONE],
        Some(Outcome::UserClosed),
    ));
    initial.extend(cost_card(world, "other", 4, &[ONE], Some(Outcome::Pass)));
    initial.extend(cost_card(world, "alpha", 5, &[ONE], None));
    initial.push(Write::CardCreated(NewCard {
        key: "cost-import".to_owned(),
        id: Some(6),
        repo: "alpha".to_owned(),
        title: "Imported completion".to_owned(),
        body: ONE.to_owned(),
        column: CardColumn::Done,
        labels: vec![],
        origin: CardOrigin::Import,
        origin_key: Some("historical".to_owned()),
        actor: CardActor::Import,
        at_ms: FROM,
    }));

    initial.extend(message(101, "card-1-attempt-1", FROM - 60, 1000, 0));
    initial.extend(message(102, "card-2-attempt-1", FROM - 60, 999, 0));
    initial.extend(message(103, "card-1-attempt-2", FROM + 11, 9999, 0));
    initial.extend(message(106, "card-4-attempt-1", FROM, 250, 0));
    initial.extend(message(107, "card-3-attempt-1", FROM, 600, 0));
    initial.extend(message(108, "card-5-attempt-1", FROM, 700, 0));
    for (card, attempt) in [(1, 2), (2, 1)] {
        let item = ItemId::new(crate::board::item_id("alpha", card));
        initial.push(Write::VerdictStarted(VerdictStart {
            item: item.clone(),
            attempt,
            run: 1,
            command: "fixture-check".to_owned(),
            pid: 1,
            pid_started_ms: FROM + 10,
            started_ms: FROM + 10,
        }));
        initial.push(Write::VerdictEnded(VerdictEnd {
            item,
            attempt,
            run: 1,
            result: RunResult::Pass,
            exit_code: Some(0),
            duration_ms: 0,
            verdict_line: None,
            tail: None,
            ended_ms: FROM + 10,
        }));
    }
    world.state.identities["a"]
        .store
        .writer()
        .write(initial)
        .await
        .unwrap();
}
