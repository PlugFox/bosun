//! The reflection projection over the same synthetic store as the local RPC.

use bosun_core::{Ctx, Event, Item, ItemId, SpawnMode, ToolCall, step};
use bosun_store::{AttemptTiming, NewItem, RunStart, StepSum, VerdictStart, Write};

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
