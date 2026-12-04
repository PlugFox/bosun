//! The reflection projection over the same synthetic store as the local RPC.

use bosun_core::{
    Ctx, Event, Exit, Item, ItemId, RunResult, SpawnMode, ToolCall, UserCommand, step,
};
use bosun_store::{
    AttemptTiming, CardActor, CardColumn, CardOrigin, NewCard, NewItem, RunEnd, RunStart, Snapshot,
    StepSum, VerdictEnd, VerdictStart, Write,
};

use super::*;

const FROM: i64 = 1_700_000_000_000;
const TO: i64 = FROM + 20_000;
const WEEK: i64 = 604_800_000;

async fn reflect(addr: SocketAddr, headers: &str, params: Value) -> Value {
    rpc_response(&post(addr, "/rpc", headers, &call("reflect.get", params)).await)
}

#[tokio::test]
async fn web_reflect_requires_bounded_range() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let headers = auth(addr, token);
        for params in [
            json!({"identity": "a", "from_ms": FROM, "to_ms": FROM + WEEK + 1}),
            json!({"identity": "a", "from_ms": i64::MIN, "to_ms": i64::MAX}),
            json!({"identity": "a", "from_ms": FROM, "to_ms": FROM}),
            json!({"identity": "a", "from_ms": FROM, "to_ms": FROM - 1}),
            json!({"identity": "a", "to_ms": TO}),
            json!({"identity": "a", "from_ms": FROM}),
        ] {
            let reply = reflect(addr, &headers, params.clone()).await;
            assert_eq!(reply["error"]["code"], code::INVALID_PARAMS, "{params}");
        }
        let valid = reflect(
            addr,
            &headers,
            json!({"identity": "a", "from_ms": FROM, "to_ms": FROM + WEEK}),
        )
        .await;
        assert_eq!(valid["result"]["groups"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn web_reflect_reads_require_authorization_and_a_served_scope() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let request = call(
            "reflect.get",
            json!({"identity": "a", "from_ms": FROM, "to_ms": TO}),
        );
        for (headers, expected) in [
            (format!("Host: {addr}\r\n"), 401),
            (auth(addr, TOKEN), 401),
            (
                format!("{}Origin: http://foreign.invalid\r\n", auth(addr, token)),
                403,
            ),
        ] {
            status(&post(addr, "/rpc", &headers, &request).await, expected);
        }
        let headers = auth(addr, token);
        let other = reflect(
            addr,
            &headers,
            json!({"identity": "unserved", "from_ms": FROM, "to_ms": TO}),
        )
        .await;
        assert_eq!(other["error"]["code"], code::UNKNOWN_IDENTITY);
        let repo = reflect(
            addr,
            &headers,
            json!({"identity": "a", "from_ms": FROM, "to_ms": TO, "repo": "beta"}),
        )
        .await;
        assert_eq!(repo["error"]["code"], code::INVALID_PARAMS);

        for method in ["item.get", "report.exact", "session.get"] {
            let reply = post(
                addr,
                "/rpc",
                &headers,
                &call(method, json!({"identity": "a"})),
            )
            .await;
            assert_eq!(
                rpc_response(&reply)["error"]["code"],
                code::METHOD_NOT_FOUND,
                "{method}"
            );
        }
    })
    .await;
}

async fn seed_attempt(
    world: &World,
    repo: &str,
    card: u64,
    provider: &str,
    started_ms: i64,
    timing: Option<[u64; 4]>,
) {
    let repo_config = &world.config().repos[repo];
    let id = ItemId::new(crate::board::item_id(repo, card));
    let claim = step(&Item::new(id.clone()), &Event::Claim, &Ctx::at(started_ms)).unwrap();
    let running = step(&claim.item, &Event::ClaimConfirmed, &Ctx::at(started_ms)).unwrap();
    let session_key = format!("session-{repo}-{card}");
    let mut writes = vec![
        Write::Item(NewItem {
            item: id.clone(),
            name: repo.to_owned(),
            repo: repo_config.key.clone(),
            card_key: Some(card.to_string()),
            at_ms: started_ms,
        }),
        Write::Transition {
            stepped: claim,
            at_ms: started_ms,
        },
        Write::Transition {
            stepped: running,
            at_ms: started_ms,
        },
        Write::Run(RunStart {
            item: id.clone(),
            attempt: 1,
            spawn: 1,
            mode: SpawnMode::Fresh,
            provider: provider.to_owned(),
            session_key: session_key.clone(),
            started_ms,
            start_sha: None,
            effort: None,
            preset: None,
        }),
    ];
    if let Some([session_ms, verdict_ms, parked_ms, other_ms]) = timing {
        let steps = [
            ("session", false, 1, session_ms),
            ("verdict", false, 2, verdict_ms),
            ("verdict", true, 1, 80),
            ("parked", false, 1, parked_ms),
        ]
        .map(|(name, nested, spans, elapsed_ms)| StepSum {
            step: name.to_owned(),
            nested,
            spans,
            elapsed_ms,
            git: 0,
        });
        let total_ms = session_ms + verdict_ms + parked_ms + other_ms;
        for run in [1, 2] {
            writes.push(Write::VerdictStarted(VerdictStart {
                item: id.clone(),
                attempt: 1,
                run,
                command: "synthetic-verdict-arguments".to_owned(),
                pid: run,
                pid_started_ms: started_ms,
                started_ms,
            }));
        }
        writes.push(Write::AttemptTiming(AttemptTiming {
            item: id,
            attempt: 1,
            total_ms,
            steps: steps.into(),
            at_ms: started_ms + 2_000,
        }));
        if provider == "claude" {
            writes.extend(claude_message(card, &session_key, started_ms));
        }
    }
    world.state.identities[&repo_config.identity]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
}

fn claude_message(card: u64, session: &str, started_ms: i64) -> Vec<Write> {
    let mut writes = crate::view_tests::message(card, session, started_ms, card * 100, 0);
    let version = bosun_ingest::claude::PARSER_VERSION;
    for write in &mut writes {
        match write {
            Write::SourceFile(file) => file.parser_version = version,
            Write::Message {
                message,
                parser_version,
            } => {
                *parser_version = version;
                message.usage.raw = json!({"synthetic-transcript-field": "hidden"});
                message.tool_calls.insert(
                    format!("call-{card}"),
                    ToolCall {
                        name: "Bash".to_owned(),
                        target: Some("synthetic-command".to_owned()),
                        command_text: Some("synthetic-command synthetic-arguments".to_owned()),
                        call_ts_ms: Some(started_ms),
                        result_ts_ms: Some(started_ms + 100),
                        ..ToolCall::default()
                    },
                );
            }
            _ => unreachable!("the fixture is one source file and one message"),
        }
    }
    writes
}

#[tokio::test]
async fn web_reflect_timing_matches_the_cli() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    for (repo, card, provider, start, timing) in [
        ("alpha", 1, "claude", FROM, Some([1_000, 300, 500, 200])),
        ("alpha", 2, "claude", FROM + 2_000, Some([400, 100, 0, 350])),
        ("alpha", 3, "claude", TO - 1, None),
        ("alpha", 4, "codex", FROM + 4_000, Some([600, 250, 50, 50])),
        ("alpha", 5, "claude", TO, None),
        ("alpha", 6, "codex", FROM - 1, None),
        ("gamma", 7, "agy", FROM, None),
        ("beta", 8, "claude", FROM, None),
    ] {
        seed_attempt(&world, repo, card, provider, start, timing).await;
    }
    let params = json!({"identity": "a", "from_ms": FROM, "to_ms": TO, "repo": "alpha"});
    let cli = world.ok("reflect.get", params.clone()).await;
    with_server(world, async move |addr, token| {
        let headers = auth(addr, token);
        let web = reflect(addr, &headers, params).await["result"].clone();
        for key in ["identity", "from_ms", "to_ms", "repo"] {
            assert_eq!(web[key], cli[key], "{key}");
        }
        assert_eq!(web["repositories"], json!(["alpha", "gamma"]));
        let groups = web["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        for (web, cli) in groups.iter().zip(cli["groups"].as_array().unwrap()) {
            assert_group(web, cli);
        }
        assert_eq!(groups[0]["provider"], "claude");
        assert_eq!(groups[0]["items"], 3);
        assert_eq!(groups[0]["attempts"], 3);
        assert_eq!(groups[0]["timed_attempts"], 2);
        assert_eq!(groups[0]["wall_ms"], 2_350);
        assert_eq!(groups[0]["parked_ms"], 500);
        assert_eq!(groups[0]["other_ms"], 550);
        assert_eq!(groups[0]["steps"][1], json!({"step": "verdict", "attempts": 2, "total_ms": 400, "median_ms": 100, "p90_ms": 300}));
        assert_eq!(groups[0]["slowest"][0]["item"], "alpha#1");
        assert_eq!(groups[0]["slowest"][0]["eqv"], 100);
        assert_eq!(groups[0]["session"]["tools_ms"], 200);
        assert!(cli["groups"][0]["session"]["commands"].to_string().contains("synthetic-command"));
        assert!(!web.to_string().contains("synthetic-"));
        assert_eq!(groups[1]["provider"], "codex");
        assert!(groups[1]["session"].is_null());
        assert!(groups[1]["session_reason"].is_string());
        assert!(groups[1]["tokens"].is_null());

        let all = reflect(addr, &headers, json!({"identity": "a", "from_ms": FROM, "to_ms": TO})).await;
        assert_eq!(all["result"]["groups"].as_array().unwrap().len(), 3);
        assert_eq!(all["result"]["groups"][2]["repo"]["name"], "gamma");
    }).await;
}

fn assert_group(web: &Value, cli: &Value) {
    for key in [
        "repo",
        "provider",
        "items",
        "attempts",
        "timed_attempts",
        "wall_ms",
        "parked_ms",
        "other_ms",
        "session_reason",
        "slowest",
    ] {
        assert_eq!(web[key], cli[key], "{key}");
    }
    let outer = cli["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| step["nested"] == false);
    let steps = web["steps"].as_array().unwrap();
    assert_eq!(steps.len(), outer.clone().count());
    for (web, cli) in steps.iter().zip(outer) {
        for key in ["step", "attempts", "total_ms", "median_ms", "p90_ms"] {
            assert_eq!(web[key], cli[key], "{} {key}", cli["step"]);
        }
    }
    let covered = steps
        .iter()
        .map(|step| step["total_ms"].as_u64().unwrap())
        .sum::<u64>();
    assert_eq!(web["wall_ms"], covered + web["other_ms"].as_u64().unwrap());
    for key in ["model_ms", "tools_ms", "subagent_ms", "untimed_calls"] {
        assert_eq!(web["session"][key], cli["session"][key], "{key}");
    }
    assert!(web["session"].get("commands").is_none());
    assert_eq!(
        web["tokens"]["eqv_per_attempt_median"],
        cli["tokens"]["eqv_per_attempt_median"]
    );
    assert!(web.get("done").is_none());
}

struct DeliveryFixture {
    item: Item,
    writes: Vec<Write>,
}

impl DeliveryFixture {
    fn new(world: &World, repo: &str, card: u64, at_ms: i64) -> Self {
        let id = ItemId::new(crate::board::item_id(repo, card));
        let writes = vec![Write::Item(NewItem {
            item: id.clone(),
            name: repo.to_owned(),
            repo: world.config().repos[repo].key.clone(),
            card_key: Some(card.to_string()),
            at_ms,
        })];
        Self {
            item: Item::new(id),
            writes,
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
        let item = self.item.id.clone();
        self.writes.push(Write::Snapshot(Snapshot {
            item: item.clone(),
            key: format!("{item}/{at_ms}"),
            taken_ms: at_ms,
            hash: format!("snapshot-{at_ms}"),
            body: String::new(),
            contract_json: json!({"preset_first": "priority", "preset": preset,
                "session_model": bosun_core::DEFAULT_REFERENCE_MODEL, "session_effort": "low"})
            .to_string(),
            comments_json: "[]".to_owned(),
            config_hash: None,
            policy_hash: None,
            base_sha: None,
            branch: None,
            base_refs_json: None,
            base_stash_json: None,
        }));
        self.apply(&Event::ClaimConfirmed, at_ms);
        let current = self.item.attempt.as_ref().unwrap();
        let (attempt, spawn) = (current.number, current.spawn);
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
        let ended_ms = at_ms + 100;
        self.writes.push(Write::RunEnded(RunEnd {
            item: item.clone(),
            attempt,
            spawn,
            exit: Exit::Ok,
            ended_ms,
            head_sha: None,
            background_out: None,
            reason: None,
            resume_note: None,
        }));
        self.apply(
            &Event::Exited {
                attempt,
                spawn,
                exit: Exit::Ok,
                text: String::new(),
            },
            ended_ms,
        );
        self.apply(
            &Event::Preconditions {
                attempt,
                passed: true,
            },
            ended_ms,
        );
        for (index, &result) in results.iter().enumerate() {
            let run = self.item.attempt.as_ref().unwrap().run;
            let started_ms = at_ms + 200 + i64::try_from(index).unwrap() * 100;
            let ended_ms = started_ms + 10;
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
                duration_ms: 10,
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

fn completion_fixture(
    world: &World,
    repo: &str,
    card: u64,
    at_ms: i64,
    manual: bool,
) -> Vec<Write> {
    let mut fixture = DeliveryFixture::new(world, repo, card, at_ms - 1);
    fixture.apply(&Event::Claim, at_ms - 1);
    fixture.apply(&Event::ClaimConfirmed, at_ms - 1);
    if manual {
        fixture.apply(&Event::User(UserCommand::ManualDone), at_ms);
    } else {
        fixture.apply(
            &Event::Exited {
                attempt: 1,
                spawn: 1,
                exit: Exit::Ok,
                text: String::new(),
            },
            at_ms,
        );
        fixture.apply(
            &Event::Preconditions {
                attempt: 1,
                passed: true,
            },
            at_ms,
        );
        fixture.apply(
            &Event::Verdict {
                attempt: 1,
                run: 1,
                result: RunResult::Pass,
            },
            at_ms,
        );
        fixture.apply(&Event::Landed, at_ms);
    }
    fixture.writes
}

#[tokio::test]
async fn web_execution_profiles_match_cli_delivery_across_ranges_and_repositories() {
    let world = World::with_repos("", true, &[("sample", "a"), ("standby", "a")]).await;
    let mut fallback = DeliveryFixture::new(&world, "sample", 1, FROM);
    fallback.run(FROM + 1, "fallback", "economy", &[RunResult::Pass]);
    fallback
        .writes
        .extend(claude_message(1, "fallback", FROM + 2));
    let mut mixed = DeliveryFixture::new(&world, "sample", 2, FROM);
    mixed.run(
        FROM + 1,
        "first",
        "economy",
        &[RunResult::Fail, RunResult::Fail],
    );
    mixed.apply(&Event::User(UserCommand::Requeue), FROM + 1_000);
    let late = FROM + 2_000;
    mixed.run(late, "second", "alternate", &[RunResult::Pass]);
    world.state.identities["a"]
        .store
        .writer()
        .write(
            [
                fallback.writes,
                mixed.writes,
                completion_fixture(&world, "standby", 3, late, false),
            ]
            .concat(),
        )
        .await
        .unwrap();

    let fallback = json!({
        "profile": {"type": "run", "provider": "claude", "model": bosun_core::DEFAULT_REFERENCE_MODEL,
            "effort": "low", "preset": "economy"},
        "first_verdicts": {"passed": 1, "total": 2}, "completed": 1,
        "eqv_per_completed_card": {"median": 100, "total": 100, "samples": 1},
    });
    let missing = json!({"median": null, "total": null, "samples": 0});
    let mixed = json!({
        "profile": {"type": "mixed"}, "first_verdicts": {"passed": 0, "total": 0},
        "completed": 1, "eqv_per_completed_card": missing,
    });
    let unknown = json!({
        "profile": {"type": "run", "provider": null, "model": null, "effort": null, "preset": null},
        "first_verdicts": {"passed": 0, "total": 0}, "completed": 1, "eqv_per_completed_card": missing,
    });
    let mut cases = Vec::new();
    for (from_ms, to_ms, repo, expected) in [
        (
            FROM,
            TO,
            None,
            vec![
                ("sample", &fallback),
                ("sample", &mixed),
                ("standby", &unknown),
            ],
        ),
        (
            FROM,
            TO,
            Some("sample"),
            vec![("sample", &fallback), ("sample", &mixed)],
        ),
        (FROM, late, Some("sample"), vec![("sample", &fallback)]),
        (late, TO, Some("sample"), vec![("sample", &mixed)]),
    ] {
        let params = json!({"identity": "a", "from_ms": from_ms, "to_ms": to_ms, "repo": repo});
        let cli = world.ok("reflect.get", params.clone()).await;
        let rows = cli["delivery_groups"].as_array().unwrap();
        assert_eq!(rows.len(), expected.len(), "{params}");
        for (row, (repo, expected)) in rows.iter().zip(expected) {
            assert_eq!(row["repo"]["name"], repo);
            for (key, value) in expected.as_object().unwrap() {
                assert_eq!(&row[key], value, "{params}, {repo}, {key}");
            }
        }
        cases.push((params, cli));
    }
    with_server(world, async move |addr, token| {
        let headers = auth(addr, token);
        for (params, cli) in cases {
            let web = reflect(addr, &headers, params.clone()).await;
            for key in ["identity", "from_ms", "to_ms", "repo", "delivery_groups"] {
                assert_eq!(web["result"][key], cli[key], "{params}, {key}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn web_delivery_bins_stay_in_the_selected_repository() {
    const DAY: i64 = 86_400_000;
    const BOUNDARY: i64 = 20_000 * DAY;
    let world =
        World::with_repos("", true, &[("alpha", "a"), ("sparse", "a"), ("beta", "b")]).await;
    let mut writes: Vec<_> = (1..=52)
        .flat_map(|card| completion_fixture(&world, "alpha", card, BOUNDARY - 1, false))
        .collect();
    writes.extend(completion_fixture(&world, "sparse", 53, BOUNDARY, false));
    writes.extend(completion_fixture(&world, "sparse", 54, BOUNDARY, true));
    writes.push(Write::CardCreated(NewCard {
        key: "imported-done".to_owned(),
        id: Some(55),
        repo: "sparse".to_owned(),
        title: "Imported completion".to_owned(),
        body: String::new(),
        column: CardColumn::Done,
        labels: vec![],
        origin: CardOrigin::Import,
        origin_key: Some("historical".to_owned()),
        actor: CardActor::Import,
        at_ms: BOUNDARY,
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
        .write(completion_fixture(&world, "beta", 1, BOUNDARY, false))
        .await
        .unwrap();
    with_server(world, async move |addr, token| {
        let headers = auth(addr, token);
        let request = json!({ "identity": "a", "from_ms": BOUNDARY - 1, "to_ms": BOUNDARY + DAY });
        let all = reflect(addr, &headers, request.clone()).await;
        assert_eq!(all["result"]["delivery"]["completed"], 53);
        assert_eq!(
            all["result"]["delivery_buckets"][0]["delivery"]["completed"],
            52
        );
        let mut selected = request;
        selected["repo"] = json!("sparse");
        let sparse = reflect(addr, &headers, selected).await;
        assert_eq!(sparse["result"]["repo"]["name"], "sparse");
        assert_eq!(sparse["result"]["delivery"]["completed"], 1);
        let bins = sparse["result"]["delivery_buckets"].as_array().unwrap();
        assert_eq!(bins.len(), 2);
        assert_eq!(bins[0]["delivery"]["completed"], 0);
        assert_eq!(bins[1]["from_ms"], BOUNDARY);
        assert_eq!(bins[1]["delivery"], sparse["result"]["delivery"]);
    })
    .await;
}
