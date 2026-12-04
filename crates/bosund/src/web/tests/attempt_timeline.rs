//! Attempt timeline HTTP tests over isolated stores and synthetic transition histories.

use bosun_core::{Ctx, Event, Exit, Item, ItemId, RunResult, SpawnMode, UserCommand, step};
use bosun_store::{AttemptTiming, NewItem, RunStart, StepSum, VerdictEnd, VerdictStart, Write};

use super::*;

const START: i64 = 1_700_000_000_000;
const WAIT: i64 = 300_000;
const METHOD: &str = "card.attempt_timeline";

struct History {
    item: Item,
    writes: Vec<Write>,
}

impl History {
    fn new(world: &World, repo: &str, card: u64) -> Self {
        let item = ItemId::new(crate::board::item_id(repo, card));
        let mut history = Self {
            item: Item::new(item.clone()),
            writes: vec![Write::Item(NewItem {
                item,
                name: repo.to_owned(),
                repo: world.config().repos[repo].key.clone(),
                card_key: Some(card.to_string()),
                at_ms: START,
            })],
        };
        history.advance(START, &Event::Claim);
        history.advance(START, &Event::ClaimConfirmed);
        history
    }

    fn advance(&mut self, at_ms: i64, event: &Event) {
        let mut ctx = Ctx::at(at_ms);
        ctx.rules.unready_cap = 20;
        let stepped = step(&self.item, event, &ctx).unwrap();
        self.item = stepped.item.clone();
        self.writes.push(Write::Transition { stepped, at_ms });
    }

    fn verify(&mut self, at_ms: i64) {
        let attempt = self.item.attempt.as_ref().unwrap();
        let (number, spawn) = (attempt.number, attempt.spawn);
        self.advance(
            at_ms,
            &Event::Exited {
                attempt: number,
                spawn,
                exit: Exit::Ok,
                text: String::new(),
            },
        );
        self.advance(
            at_ms,
            &Event::Preconditions {
                attempt: number,
                passed: true,
            },
        );
    }

    fn start_verdict(&mut self, at_ms: i64) {
        let attempt = self.item.attempt.as_ref().unwrap();
        self.writes.push(Write::VerdictStarted(VerdictStart {
            item: self.item.id.clone(),
            attempt: attempt.number,
            run: attempt.run,
            command: "synthetic private command".to_owned(),
            pid: attempt.run,
            pid_started_ms: at_ms,
            started_ms: at_ms,
        }));
    }

    fn verdict(&mut self, at_ms: i64, result: RunResult, duration_ms: u64) {
        self.start_verdict(at_ms);
        let attempt = self.item.attempt.as_ref().unwrap();
        let (number, run) = (attempt.number, attempt.run);
        let ended_ms = at_ms + i64::try_from(duration_ms).unwrap();
        self.writes.push(Write::VerdictEnded(VerdictEnd {
            item: self.item.id.clone(),
            attempt: number,
            run,
            result,
            exit_code: None,
            duration_ms,
            verdict_line: None,
            tail: Some("synthetic private output".to_owned()),
            ended_ms,
        }));
        self.advance(
            ended_ms,
            &Event::Verdict {
                attempt: number,
                run,
                result,
            },
        );
    }

    async fn save(self, world: &World) {
        world.state.identities["a"]
            .store
            .writer()
            .write(self.writes)
            .await
            .unwrap();
    }
}

async fn timeline(addr: SocketAddr, token: &str, repo: &str, card: u64) -> Value {
    read_rpc(
        addr,
        token,
        METHOD,
        json!({"identity": "a", "repo": repo, "card": card}),
    )
    .await
}

#[tokio::test]
async fn web_attempt_timeline_matches_reflect_after_wait_and_retry() {
    let world = World::with_queue("", true).await;
    let mut history = History::new(&world, "alpha", 8);
    let holder = crate::leases::Holder::Item(history.item.id.clone()).label();
    for (resource, filed_ms, at_ms) in [
        ("rig", START - 500, START - 300),
        ("rig", START + 200, START + 400),
        ("build", START + 200, START + 400),
        ("rig", START + WAIT + 1_600, START + WAIT + 1_630),
    ] {
        history.writes.extend([
            Write::LeaseFiled {
                item: Some(history.item.id.clone()),
                holder: holder.clone(),
                resource: resource.to_owned(),
                filed_ms,
            },
            Write::LeaseGranted {
                holder: holder.clone(),
                resource: resource.to_owned(),
                filed_ms,
                at_ms,
            },
        ]);
    }
    history.writes.push(Write::Run(RunStart {
        item: history.item.id.clone(),
        attempt: 1,
        spawn: 1,
        mode: SpawnMode::Fresh,
        provider: "claude".to_owned(),
        session_key: "synthetic-private-session".to_owned(),
        started_ms: START + 400,
        start_sha: None,
        effort: None,
        preset: None,
    }));
    history.verify(START + 1_200);
    history.verdict(START + 1_200, RunResult::Fail, 100);
    history.verdict(START + 1_300, RunResult::Unready, 50);
    history.advance(START + 1_350 + WAIT, &Event::Tick);
    history.verdict(START + 1_350 + WAIT, RunResult::Pass, 250);
    history.advance(START + 1_650 + WAIT, &Event::Landed);
    history.writes.push(Write::AttemptTiming(AttemptTiming {
        item: history.item.id.clone(),
        attempt: 1,
        total_ms: 301_650,
        steps: [
            ("session", false, 1, 800),
            ("parked", false, 1, 300_000),
            ("verdict", false, 3, 400),
            ("verdict", true, 1, 90),
            ("verdict checkout", true, 2, 25),
        ]
        .map(|(name, nested, spans, elapsed_ms)| StepSum {
            step: name.to_owned(),
            nested,
            spans,
            elapsed_ms,
            git: 0,
        })
        .into(),
        at_ms: START + 1_650 + WAIT,
    }));
    history.save(&world).await;
    let reflect = world
        .ok(
            "reflect.get",
            json!({"identity": "a", "repo": "alpha", "from_ms": START, "to_ms": START + WAIT + 2_000}),
        )
        .await;
    with_server(world, async move |addr, token| {
        let reply = timeline(addr, token, "alpha", 8).await;
        let group = &reflect["groups"][0];
        let attempt = &group["slowest"][0];
        assert_eq!(
            reply["result"],
            json!({"identity": "a", "repo": "alpha", "card": 8, "older_attempts": false, "attempts": [{
                "attempt": 1, "started_ms": START, "state": "passed_on_repeat",
                "session_ms": attempt["session_ms"], "resource_wait_ms": 230, "parked_ms": group["parked_ms"],
                "verdict_ms": attempt["verdict_ms"], "older_verifications": false,
                "verifications": [
                    {"run": 1, "result": "fail", "duration_ms": 100},
                    {"run": 2, "result": "unready", "duration_ms": 50},
                    {"run": 3, "result": "pass", "duration_ms": 250},
                ],
            }]}),
        );
    })
    .await;
}

#[tokio::test]
async fn web_attempt_timeline_preserves_pending_and_stopped_observations() {
    let world = World::with_queue("", true).await;
    let mut history = History::new(&world, "alpha", 8);
    history.verify(START + 10);
    history.verdict(START + 10, RunResult::Fail, 20);
    history.start_verdict(START + 30);
    history.writes.push(Write::ChildGone {
        pid: 2,
        started_ms: START + 30,
    });
    history.advance(
        START + 40,
        &Event::Verdict {
            attempt: 1,
            run: 2,
            result: RunResult::Fail,
        },
    );
    history.verify(START + 50);
    history.start_verdict(START + 50);
    history.save(&world).await;
    with_server(world, async |addr, token| {
        let reply = timeline(addr, token, "alpha", 8).await;
        let attempts = reply["result"]["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2);
        let pending = &attempts[0];
        assert_eq!(pending["attempt"], 2);
        assert_eq!(pending["state"], "pending");
        for elapsed in ["session_ms", "resource_wait_ms", "parked_ms", "verdict_ms"] {
            assert_eq!(pending.get(elapsed), Some(&Value::Null));
        }
        assert_eq!(
            pending["verifications"],
            json!([{"run": 3, "result": "pending", "duration_ms": null}]),
        );
        assert_eq!(attempts[1]["attempt"], 1);
        assert_eq!(attempts[1]["state"], "stopped");
        assert_eq!(
            attempts[1]["verifications"],
            json!([{"run": 1, "result": "fail", "duration_ms": 20},
                   {"run": 2, "result": "incomplete", "duration_ms": null}]),
        );
    })
    .await;
}

#[tokio::test]
async fn web_attempt_timeline_bounds_one_card_in_one_repository() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    History::new(&world, "gamma", 18).save(&world).await;
    History::new(&world, "alpha", 8).save(&world).await;
    let mut history = History::new(&world, "alpha", 18);
    for attempt in 1..=21 {
        let at = START + attempt;
        history.advance(at, &Event::User(UserCommand::Restart));
        history.advance(at, &Event::ClaimConfirmed);
    }
    let mut at = START + 100;
    history.verify(at);
    for _ in 0..11 {
        history.verdict(at, RunResult::Unready, 1);
        at += 1 + WAIT;
        history.advance(at, &Event::Tick);
    }
    history.verdict(at, RunResult::Pass, 1);
    history.save(&world).await;
    with_server(world, async |addr, token| {
        let reply = timeline(addr, token, "alpha", 18).await;
        let result = &reply["result"];
        let attempts = result["attempts"].as_array().unwrap();
        assert_eq!(result["older_attempts"], true);
        assert_eq!(attempts.len(), 20);
        assert_eq!(attempts[0]["attempt"], 22);
        assert_eq!(attempts[19]["attempt"], 3);
        assert_eq!(attempts[0]["older_verifications"], true);
        let runs = attempts[0]["verifications"].as_array().unwrap();
        assert_eq!(runs.len(), 10);
        assert_eq!(runs[0]["run"], 3);
        assert_eq!(runs[9]["run"], 12);
        for (repo, card) in [("alpha", 8), ("gamma", 18)] {
            let other = timeline(addr, token, repo, card).await;
            let attempts = other["result"]["attempts"].as_array().unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0]["state"], "running");
        }
        assert_eq!(
            timeline(addr, token, "gamma", 8).await["result"]["attempts"],
            json!([])
        );
        assert_eq!(
            timeline(addr, token, "beta", 18).await["error"]["code"],
            code::INVALID_PARAMS,
        );
    })
    .await;
}
