//! `heat.evaluate` and `heat.list` (#11 D) over the served state of two identities
//! (`notify_tests::World`): `a` with repository `alpha`, `b` with `beta`, each its own store.
//! Synthetic Claude transcripts of run sessions are ingested into `b` only.

use bosun_core::{
    Ctx, Event, Exit, Item, ItemId, SpawnMode, Stepped, canonical_path, step, style_of,
};
use bosun_store::{NewItem, RunEnd, RunStart, Write};
use serde_json::{Value, json};

use crate::notify_tests::World;

const DAY: i64 = 24 * 60 * 60 * 1000;

/// The run sessions of `b`; the first five read `src/big.rs`.
fn session(n: usize) -> String {
    format!("00000000-0000-4000-8000-2260000000{n:02}")
}

/// `ms` since the epoch as an RFC 3339 UTC timestamp.
fn timestamp(ms: i64) -> String {
    let days = ms.div_euclid(DAY);
    let in_day = ms.rem_euclid(DAY);
    // H. Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    )
}

/// One transcript line of `session` in `cwd`.
fn line(session: &str, cwd: &str, n: usize, at_ms: i64, body: &Value) -> String {
    let mut record = json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": cwd,
        "sessionId": session,
        "version": "0.0.0",
        "gitBranch": "main",
        "uuid": format!("00000000-0000-4000-8000-3260000{n:05}"),
        "timestamp": timestamp(at_ms),
        "entrypoint": "cli",
    });
    for (k, v) in body.as_object().unwrap() {
        record[k] = v.clone();
    }
    let mut text = record.to_string();
    text.push('\n');
    text
}

fn assistant(id: &str, content: &Value) -> Value {
    json!({
        "type": "assistant",
        "requestId": format!("req_{id}"),
        "message": {
            "id": format!("msg_{id}"),
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-5-5",
            "content": content,
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 2,
                "cache_creation_input_tokens": 30,
                "cache_read_input_tokens": 500,
                "cache_creation": {"ephemeral_5m_input_tokens": 30, "ephemeral_1h_input_tokens": 0},
                "output_tokens": 20,
                "service_tier": "standard"
            }
        }
    })
}

/// Ten run sessions of one item of `beta` in `b`'s store and its projects directory, inside the
/// 14 days before now; five of them read `src/big.rs`.
async fn seed_b(world: &World) {
    seed(world, 0, 0).await;
}

/// Ten run sessions of one item of `b`'s repository `index` (sessions and records numbered from
/// `base`) in `b`'s store and its projects directory, inside the 14 days before now; five of
/// them read `src/big.rs`.
async fn seed(world: &World, index: usize, base: usize) {
    let served = &world.state.identities["b"];
    let (name, repo) = &served.repos.snapshot().list[index].clone();
    let cwd = world.dir.path().join(name).display().to_string();
    let big = world
        .dir
        .path()
        .join(name)
        .join("src")
        .join("big.rs")
        .display()
        .to_string();
    let projects = world.dir.path().join("b").join("claude").join("projects");
    let dir = projects.join(format!("-synthetic-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    let start = crate::overview::now_ms() - DAY;
    let mut n = base * 100;
    for s in 0..10 {
        let id = session(base + s);
        let at = start + i64::try_from(s).unwrap() * 60_000;
        let mut text = String::new();
        n += 1;
        let first = assistant(
            &format!("2260000000000000{n:05}"),
            &json!([{"type": "text", "text": "Synthetic."}]),
        );
        text.push_str(&line(&id, &cwd, n, at, &first));
        if s < 5 {
            n += 1;
            let tool = format!("toolu_2260000000000000{n:05}");
            let read = assistant(
                &format!("2260000000000000{n:05}"),
                &json!([{"type": "tool_use", "id": tool, "name": "Read",
                         "input": {"file_path": big}, "caller": {"type": "direct"}}]),
            );
            text.push_str(&line(&id, &cwd, n, at + 1000, &read));
            n += 1;
            let result = json!({
                "type": "user",
                "message": {"role": "user", "content": [
                    {"tool_use_id": tool, "type": "tool_result",
                     "content": "fn synthetic_big() {}\n".repeat(40)}
                ]}
            });
            text.push_str(&line(&id, &cwd, n, at + 2000, &result));
        }
        std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
    }

    let item = ItemId::new(format!("{name}#1"));
    let go =
        |item: &Item, event: &Event| -> Stepped { step(item, event, &Ctx::at(start)).unwrap() };
    let claimed = go(&Item::new(item.clone()), &Event::Claim);
    let running = go(&claimed.item, &Event::ClaimConfirmed);
    let mut writes = vec![
        Write::Item(NewItem {
            item: item.clone(),
            name: name.clone(),
            repo: repo.key.clone(),
            card_key: Some("1".to_owned()),
            at_ms: start,
        }),
        Write::Transition {
            stepped: claimed,
            at_ms: start,
        },
        Write::Transition {
            stepped: running,
            at_ms: start + 1,
        },
    ];
    for s in 0..10 {
        writes.push(Write::Run(RunStart {
            item: item.clone(),
            attempt: 1,
            spawn: u32::try_from(s + 1).unwrap(),
            mode: SpawnMode::Fresh,
            provider: "claude".to_owned(),
            session_key: session(base + s),
            started_ms: start + i64::try_from(s).unwrap() * 60_000,
            start_sha: None,
            effort: None,
            preset: None,
        }));
    }
    served.store.writer().write(writes).await.unwrap();
    world.ok("ingest.reingest", json!({"identity": "b"})).await;
}

/// Ends another session of the loop in `b`'s repository `index` (of its item of [`seed`]) at
/// `ended_ms`: a `Write::Run` and its `Write::RunEnded`, so the next evaluation of the
/// repository is fresh and counts what it finds again.
async fn end_session_at(world: &World, index: usize, ended_ms: i64) {
    let served = &world.state.identities["b"];
    let (name, _) = &served.repos.snapshot().list[index].clone();
    let item = ItemId::new(format!("{name}#1"));
    let runs = served.store.reader().runs(&item).await.unwrap();
    let spawn = u32::try_from(runs.len() + 1).unwrap();
    served
        .store
        .writer()
        .write(vec![
            Write::Run(RunStart {
                item: item.clone(),
                attempt: 1,
                spawn,
                mode: SpawnMode::Fresh,
                provider: "claude".to_owned(),
                session_key: format!("00000000-0000-4000-8000-2480{index:04}{spawn:04}"),
                started_ms: ended_ms - 1000,
                start_sha: None,
                effort: None,
                preset: None,
            }),
            Write::RunEnded(RunEnd {
                item,
                attempt: 1,
                spawn,
                exit: Exit::Ok,
                head_sha: None,
                ended_ms,
                background_out: None,
                reason: None,
                resume_note: None,
            }),
        ])
        .await
        .unwrap();
}

/// Ends another session of `b`'s repository `index` at least `SETTLE_MS` before now (so an
/// evaluation started at once counts it, #263), later than every session before it.
async fn end_session(world: &World, index: usize) {
    let served = &world.state.identities["b"];
    let key = &served.repos.snapshot().list[index].1.key.clone();
    let settled = crate::overview::now_ms() - bosun_heat::SETTLE_MS;
    let newest = bosun_heat::newest_session(served.store.reader(), key, i64::MAX)
        .await
        .unwrap();
    end_session_at(world, index, newest.map_or(settled, |n| settled.max(n + 1))).await;
}

async fn evaluate(world: &World, identity: &str) -> Value {
    let result = world
        .ok("heat.evaluate", json!({"identity": identity}))
        .await;
    assert_eq!(result["identity"], identity, "{result}");
    let repos = result["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1, "{result}");
    assert_eq!(repos[0]["error"], Value::Null, "{result}");
    repos[0].clone()
}

async fn proposals(world: &World, identity: &str) -> Vec<Value> {
    let list = world
        .ok("heat.list", json!({"identity": identity, "all": true}))
        .await;
    assert_eq!(list["identity"], identity, "{list}");
    list["proposals"].as_array().unwrap().clone()
}

/// #11 D: an evaluation asked for one identity reads and writes that identity's store only; a
/// finding becomes a proposal of the identity that owns the repository at its second
/// evaluation, and a third adds none (`mutant_heat_evaluate_other_identity` evaluates `b` on
/// the calls for `a`).
#[tokio::test]
async fn an_evaluation_stores_proposals_only_in_the_identity_that_owns_the_repository() {
    let world = World::new().await;
    seed_b(&world).await;

    for _ in 0..2 {
        let a = evaluate(&world, "a").await;
        assert_eq!(a["repo"]["name"], "alpha", "{a}");
        assert_eq!(a["findings"], 0, "{a}");
        assert_eq!(a["sightings"], 0, "{a}");
    }
    assert_eq!(proposals(&world, "b").await, Vec::<Value>::new());
    assert_eq!(proposals(&world, "a").await, Vec::<Value>::new());

    let first = evaluate(&world, "b").await;
    assert_eq!(first["repo"]["name"], "beta", "{first}");
    assert_eq!(first["findings"], 1, "{first}");
    assert_eq!(first["sightings"], 1, "{first}");
    assert_eq!(first["promoted"], 0, "{first}");
    assert_eq!(proposals(&world, "b").await, Vec::<Value>::new());

    // Without a newly finished session the second call counts nothing again.
    let unchanged = evaluate(&world, "b").await;
    assert_eq!(unchanged["fresh"], false, "{unchanged}");
    assert_eq!(unchanged["waiting"], 1, "{unchanged}");
    assert_eq!(unchanged["promoted"], 0, "{unchanged}");
    assert_eq!(unchanged["forgotten"], 0, "{unchanged}");
    assert_eq!(unchanged["sightings"], 0, "{unchanged}");
    assert_eq!(proposals(&world, "b").await, Vec::<Value>::new());

    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["fresh"], true, "{second}");
    assert_eq!(second["promoted"], 1, "{second}");
    assert_eq!(second["sightings"], 0, "{second}");
    let listed = proposals(&world, "b").await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let p = &listed[0];
    assert_eq!(p["repo"]["name"], "beta", "{p}");
    assert_eq!(p["detector"], "file_read_across_runs", "{p}");
    assert_eq!(p["provider"], "claude", "{p}");
    assert_eq!(p["subject_kind"], "file", "{p}");
    let repo_key = &world.state.identities["b"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    let style = style_of(repo_key);
    assert_eq!(
        canonical_path(p["subject"].as_str().unwrap(), style),
        canonical_path("src/big.rs", style),
        "{p}"
    );
    assert_eq!(p["metric"], "file_read_sessions", "{p}");
    assert_eq!(p["unit"], "sessions", "{p}");
    assert_eq!(p["baseline_value"], 5, "{p}");
    assert_eq!(p["threshold"], 5, "{p}");
    assert!(p["target_value"].as_i64().unwrap() < 5, "{p}");
    let (from, to) = (
        p["window_from_ms"].as_i64().unwrap(),
        p["window_to_ms"].as_i64().unwrap(),
    );
    assert_eq!(to - from, 14 * DAY, "{p}");
    assert_eq!(p["estimate"], false, "{p}");
    assert_eq!(p["state"], "open", "{p}");
    assert_eq!(p["seen_count"], 2, "{p}");
    let evidence: Vec<&str> = p["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    for s in 0..5 {
        let named = format!("session {}", session(s));
        assert!(evidence.contains(&named.as_str()), "{evidence:?}");
    }

    let again = evaluate(&world, "b").await;
    assert_eq!(again["seen"], 0, "{again}");
    assert_eq!(proposals(&world, "b").await[0]["seen_count"], 2);
    end_session(&world, 0).await;
    let third = evaluate(&world, "b").await;
    assert_eq!(third["seen"], 1, "{third}");
    assert_eq!(third["sightings"], 0, "{third}");
    let listed = proposals(&world, "b").await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["seen_count"], 3, "{listed:?}");

    let list_a = world
        .ok("heat.list", json!({"identity": "a", "all": true}))
        .await;
    assert_eq!(list_a["proposals"], json!([]), "{list_a}");
    let text = list_a.to_string();
    assert!(!text.contains("beta") && !text.contains("big.rs"), "{text}");
    world.close().await;
}

/// `b`'s state of its one proposal, from `heat.list` with `all`.
async fn only(world: &World) -> Value {
    let listed = proposals(world, "b").await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    listed[0].clone()
}

/// #11 D: `heat.dismiss` takes the operator token; a dismissed proposal leaves the active list,
/// stays under `all` with its reason, and its subject is in cooldown at the next evaluation.
/// Another identity cannot dismiss it, and it cannot be dismissed twice
/// (`mutant_heat_dismiss_without_token` skips the token).
#[tokio::test]
async fn a_dismissed_proposal_leaves_the_list_and_needs_the_operator_token() {
    use bosun_api::rpc::code;

    let world = World::new().await;
    seed_b(&world).await;
    evaluate(&world, "b").await;
    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["promoted"], 1, "{second}");
    let proposal = only(&world).await;
    assert_eq!(proposal["state"], "open", "{proposal}");
    let key = proposal["key"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 16, "{key}");

    let wrong = json!({"operator": "not-the-token", "identity": "b", "key": key,
                       "reason": "synthetic"});
    assert_eq!(
        world.refused("heat.dismiss", wrong).await,
        i64::from(code::UNAUTHORIZED)
    );
    assert_eq!(only(&world).await["state"], "open");

    let params = json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key,
                        "reason": "not worth it"});
    let dismissed = world.ok("heat.dismiss", params.clone()).await;
    assert_eq!(dismissed["key"], key.as_str(), "{dismissed}");
    assert_eq!(dismissed["state"], "dismissed", "{dismissed}");
    assert_eq!(dismissed["dismiss_reason"], "not worth it", "{dismissed}");

    let active = world.ok("heat.list", json!({"identity": "b"})).await;
    assert_eq!(active["proposals"], json!([]), "{active}");
    let all = only(&world).await;
    assert_eq!(all["state"], "dismissed", "{all}");
    assert_eq!(all["dismiss_reason"], "not worth it", "{all}");

    let third = evaluate(&world, "b").await;
    assert_eq!(third["findings"], 1, "{third}");
    assert_eq!(third["cooled_down"], 1, "{third}");
    assert_eq!(third["sightings"], 0, "{third}");
    assert_eq!(only(&world).await["state"], "dismissed");

    let mut for_a = params.clone();
    for_a["identity"] = json!("a");
    assert_eq!(
        world.refused("heat.dismiss", for_a).await,
        i64::from(code::INVALID_PARAMS)
    );
    assert_eq!(only(&world).await, all);

    let again = world.call("heat.dismiss", params).await.unwrap_err();
    assert_eq!(again["code"], code::INVALID_PARAMS, "{again}");
    assert!(
        again["message"].as_str().unwrap().contains("dismissed"),
        "{again}"
    );
    assert_eq!(only(&world).await, all);
    world.close().await;
}

/// #11 D: `heat.land` takes the operator token and a commit id of 7 to 40 hex digits; the
/// landed proposal lists as `landed` by hand with its commit and its follow-up due one window
/// later, and one annotation names it in the store of the identity that owns it, none in the
/// other's. A further evaluation leaves it alone; it cannot land twice, nor for another
/// identity (`mutant_heat_land_no_annotation` writes no annotation).
#[tokio::test]
async fn a_manual_landing_is_recorded_with_an_annotation() {
    use bosun_api::rpc::code;

    let world = World::new().await;
    seed_b(&world).await;
    evaluate(&world, "b").await;
    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["promoted"], 1, "{second}");
    let proposal = only(&world).await;
    assert_eq!(proposal["state"], "open", "{proposal}");
    let key = proposal["key"].as_str().unwrap().to_owned();
    let sha = "0123456789abcdef0123456789abcdef01234567";

    let wrong = json!({"operator": "not-the-token", "identity": "b", "key": key, "sha": sha});
    assert_eq!(
        world.refused("heat.land", wrong).await,
        i64::from(code::UNAUTHORIZED)
    );
    assert_eq!(only(&world).await, proposal);
    let bad_sha =
        json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key, "sha": "xyz"});
    assert_eq!(
        world.refused("heat.land", bad_sha).await,
        i64::from(code::INVALID_PARAMS)
    );
    assert_eq!(only(&world).await, proposal);

    let params =
        json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key, "sha": sha});
    let before = crate::overview::now_ms();
    let landed = world.ok("heat.land", params.clone()).await;
    let after = crate::overview::now_ms();
    assert_eq!(landed["key"], key.as_str(), "{landed}");
    assert_eq!(landed["state"], "landed", "{landed}");

    let listed = only(&world).await;
    assert_eq!(listed, landed);
    assert_eq!(listed["state"], "landed", "{listed}");
    assert_eq!(listed["landed_how"], "manual", "{listed}");
    assert_eq!(listed["landed_sha"], sha, "{listed}");
    assert_eq!(listed["item"], Value::Null, "{listed}");
    let landed_ms = listed["landed_ms"].as_i64().unwrap();
    assert!((before..=after).contains(&landed_ms), "{listed}");
    let window =
        listed["window_to_ms"].as_i64().unwrap() - listed["window_from_ms"].as_i64().unwrap();
    assert_eq!(
        listed["followup_due_ms"].as_i64().unwrap(),
        landed_ms + window,
        "{listed}"
    );
    let active = world.ok("heat.list", json!({"identity": "b"})).await;
    assert_eq!(active["proposals"], json!([listed]), "{active}");

    let annotations = |identity: &'static str| {
        let reader = world.state.identities[identity].store.reader().clone();
        async move { reader.annotations(0, i64::MAX).await.unwrap() }
    };
    let b = annotations("b").await;
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0].ts_ms, landed_ms, "{b:?}");
    assert!(b[0].text.contains(&key) && b[0].text.contains(sha), "{b:?}");
    assert_eq!(
        b[0].repo.as_deref(),
        Some(
            world.state.identities["b"].repos.snapshot().list[0]
                .1
                .key
                .as_str()
        ),
        "{b:?}"
    );
    assert_eq!(annotations("a").await, []);

    let mut for_a = params.clone();
    for_a["identity"] = json!("a");
    assert_eq!(
        world.refused("heat.land", for_a).await,
        i64::from(code::INVALID_PARAMS)
    );
    assert_eq!(annotations("a").await, []);

    let third = evaluate(&world, "b").await;
    assert_eq!(third["findings"], 1, "{third}");
    assert_eq!(third["seen"], 0, "{third}");
    assert_eq!(third["sightings"], 0, "{third}");
    assert_eq!(third["expired"], 0, "{third}");
    assert_eq!(third["landed"], 0, "{third}");
    assert_eq!(only(&world).await, listed);

    let again = world.call("heat.land", params).await.unwrap_err();
    assert_eq!(again["code"], code::INVALID_PARAMS, "{again}");
    assert!(
        again["message"].as_str().unwrap().contains("landed"),
        "{again}"
    );
    assert_eq!(only(&world).await, listed);
    assert_eq!(annotations("b").await.len(), 1);
    world.close().await;
}

/// #11 D: an evaluation past a landed proposal's due time measures its follow-up in the same
/// batch; with no run session after the landing it waits, and at two windows it is
/// `insufficient`, listed with its outcome; `heat.list` carries the detectors' standings.
#[tokio::test]
async fn a_due_followup_is_measured_by_an_evaluation_and_listed() {
    let world = World::new().await;
    seed_b(&world).await;
    evaluate(&world, "b").await;
    end_session(&world, 0).await;
    evaluate(&world, "b").await;
    let key = only(&world).await["key"].as_str().unwrap().to_owned();
    let params = json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key});
    let landed = world.ok("heat.land", params).await;
    let due = landed["followup_due_ms"].as_i64().unwrap();
    let landed_ms = landed["landed_ms"].as_i64().unwrap();

    let served = &world.state.identities["b"];
    let repo = served.repos.snapshot().list[0].1.key.clone();
    let reader = served.store.reader();
    let waiting = bosun_heat::evaluate(reader, &repo, None, None, due)
        .await
        .unwrap();
    assert_eq!(waiting.summary.measured, 0, "{waiting:?}");
    assert!(
        matches!(&waiting.writes[..], [Write::HeatEvaluated { .. }]),
        "{waiting:?}"
    );

    let final_ms = landed_ms + 2 * 14 * DAY;
    let evaluation = bosun_heat::evaluate(reader, &repo, None, None, final_ms)
        .await
        .unwrap();
    assert_eq!(evaluation.summary.measured, 1, "{evaluation:?}");
    served
        .store
        .writer()
        .write(evaluation.writes)
        .await
        .unwrap();
    let listed = only(&world).await;
    assert_eq!(listed["state"], "measured", "{listed}");
    assert_eq!(listed["outcome"], "insufficient", "{listed}");
    assert_eq!(listed["after_value"], Value::Null, "{listed}");

    let list = world
        .ok("heat.list", json!({"identity": "b", "all": true}))
        .await;
    assert_eq!(
        list["detectors"],
        json!([{"detector": "file_read_across_runs", "measured": 0, "improved": 0,
                "dismissed": 0, "accepted": 1, "ignored": 0, "pending": 0,
                "acceptance_pct": 100, "flagged": null}]),
        "{list}"
    );
    world.close().await;
}

/// #11 D, #210: `beta` is a plain directory, so its documents cannot be listed: the evaluation
/// answers without an error, U1 is `insufficient` and D1 is sighted, then proposed at the
/// second evaluation as before (`mutant_heat_listing_failure_fails_evaluation` makes the failed
/// listing the repository's error).
#[tokio::test]
async fn an_evaluation_survives_a_repository_whose_documents_cannot_be_listed() {
    let world = World::new().await;
    seed_b(&world).await;
    let root = &world.state.identities["b"].repos.snapshot().list[0]
        .1
        .path
        .clone();
    assert!(
        bosun_git::tracked::files(&bosun_git::Git::new(root), "HEAD", &["md"]).is_err(),
        "{} must be no git repository",
        root.display()
    );

    let first = evaluate(&world, "b").await;
    assert_eq!(first["repo"]["name"], "beta", "{first}");
    assert_eq!(first["error"], Value::Null, "{first}");
    assert_eq!(first["findings"], 1, "{first}");
    assert_eq!(first["sightings"], 1, "{first}");
    let insufficient = first["insufficient"].as_array().unwrap();
    assert!(
        insufficient
            .iter()
            .any(|i| i["detector"] == "unopened_documents"
                && i["provider"] == bosun_heat::ANY_PROVIDER),
        "{first}"
    );

    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["error"], Value::Null, "{second}");
    assert_eq!(second["promoted"], 1, "{second}");
    let listed = only(&world).await;
    assert_eq!(listed["detector"], "file_read_across_runs", "{listed}");
    assert_eq!(listed["seen_count"], 2, "{listed}");
    world.close().await;
}

/// #242: two repositories of one identity that find one subject in one evaluation open two
/// sightings, each under a key of its own, and two proposals at the next evaluation, without an
/// error (`mutant_heat_proposal_key_without_repo` hashes the dedup key alone, so the second
/// repository's batch breaks the key's unique constraint).
#[tokio::test]
async fn two_repositories_with_one_subject_get_two_proposals() {
    let world = World::with(&[("a", &["alpha"]), ("b", &["beta", "gamma"])]).await;
    seed(&world, 0, 0).await;
    seed(&world, 1, 20).await;

    for (round, field) in [(0, "sightings"), (1, "promoted")] {
        if round == 1 {
            end_session(&world, 0).await;
            end_session(&world, 1).await;
        }
        let result = world.ok("heat.evaluate", json!({"identity": "b"})).await;
        let repos = result["repos"].as_array().unwrap();
        assert_eq!(repos.len(), 2, "{round}: {result}");
        for repo in repos {
            assert_eq!(repo["error"], Value::Null, "{round}: {result}");
            assert_eq!(repo["findings"], 1, "{round}: {result}");
            assert_eq!(repo[field], 1, "{round}: {result}");
        }
    }
    let listed = proposals(&world, "b").await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let mut names: Vec<&str> = listed
        .iter()
        .map(|p| p["repo"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["beta", "gamma"], "{listed:?}");
    for p in &listed {
        assert_eq!(p["detector"], "file_read_across_runs", "{p}");
        assert_eq!(p["state"], "open", "{p}");
        assert_eq!(p["seen_count"], 2, "{p}");
    }
    assert_ne!(listed[0]["key"], listed[1]["key"], "{listed:?}");
    world.close().await;
}

/// Calls `method` with `params` on identity `b`'s proposal `key` while the test holds the
/// identity's mutex of evaluations, and checks that the call waits for it: polled once, it is
/// pending; the mutex released, it is not free (the mutex is fair, so a released guard goes to
/// the first waiter, the call), and the proposal is still `open` (the call, not spawned, has not
/// run since); awaited, it completes with the proposal in state `done`. The call's path is
/// synchronous up to the lock, so its first poll queues it there however loaded the machine
/// is; a call that skips the lock leaves the mutex free.
async fn waits_for_the_lock(world: &World, method: &str, params: Value, key: &str, done: &str) {
    use std::future::Future;
    use std::task::Poll;

    let served = &world.state.identities["b"];
    let state = || async {
        let row = served.store.reader().proposal(key).await.unwrap().unwrap();
        row.state.as_str().to_owned()
    };
    let running = served.heat.lock().await;
    let call = world.call(method, params);
    tokio::pin!(call);
    let early = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
    assert!(early.is_pending(), "{method} ran under the lock: {early:?}");
    drop(running);
    assert!(
        served.heat.try_lock().is_none(),
        "{method} did not wait for the lock"
    );
    assert_eq!(state().await, "open");

    let answered = tokio::time::timeout(std::time::Duration::from_secs(30), call)
        .await
        .unwrap_or_else(|_| panic!("{method} completes once the lock is released"))
        .unwrap();
    assert_eq!(answered["state"], done, "{answered}");
    assert_eq!(state().await, done);
}

/// Identity `b`'s one proposal after two evaluations: its key.
async fn promoted(world: &World) -> String {
    seed_b(world).await;
    evaluate(world, "b").await;
    end_session(world, 0).await;
    let second = evaluate(world, "b").await;
    assert_eq!(second["promoted"], 1, "{second}");
    only(world).await["key"].as_str().unwrap().to_owned()
}

/// #242: a dismissal holds the identity's mutex of evaluations around its read and write: while
/// an evaluation holds it, the dismissal waits for it and writes nothing, and it completes once
/// the mutex is released (`mutant_heat_user_write_without_lock` dismisses without it).
#[tokio::test]
async fn a_dismiss_waits_for_a_running_evaluation() {
    let world = World::new().await;
    let key = promoted(&world).await;
    let params = json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key,
                        "reason": "synthetic"});
    waits_for_the_lock(&world, "heat.dismiss", params, &key, "dismissed").await;
    world.close().await;
}

/// #246: a manual landing holds the same mutex as a dismissal: while an evaluation holds it, the
/// landing waits for it and writes nothing, and it completes once the mutex is released
/// (`mutant_heat_land_without_lock` lands without it).
#[tokio::test]
async fn a_land_waits_for_a_running_evaluation() {
    let world = World::new().await;
    let key = promoted(&world).await;
    let params = json!({"operator": crate::notify_tests::TOKEN, "identity": "b", "key": key,
                        "sha": "abcdef1"});
    waits_for_the_lock(&world, "heat.land", params, &key, "landed").await;
    world.close().await;
}

/// #248: the timer evaluates a repository at its first tick (no stored evaluation: a
/// sighting, and the row stored), not at the next (nothing new), and `SETTLE_MS` after another
/// session of it ended, at the next tick, freshly: the sighting is promoted.
#[tokio::test]
async fn a_finished_session_is_evaluated_at_the_next_tick() {
    use bosun_heat::SETTLE_MS;

    let world = World::new().await;
    seed_b(&world).await;
    let served = &world.state.identities["b"];
    let key = served.repos.snapshot().list[0].1.key.clone();
    let now = crate::overview::now_ms();

    let first = served.heat.tick("b", now).await;
    assert_eq!(first.len(), 1, "{first:?}");
    let (evaluated, summary) = &first[0];
    assert_eq!(evaluated, &key);
    assert_eq!(summary.error, None, "{summary:?}");
    assert!(summary.fresh, "{summary:?}");
    assert_eq!(summary.sightings, 1, "{summary:?}");
    let row = served
        .store
        .reader()
        .heat_evaluation(&key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.at_ms, row.tried_ms, row.error.as_deref()),
        (Some(now), now, None)
    );
    assert!(row.took_ms.is_some(), "{row:?}");

    let second = served.heat.tick("b", now + 60_000).await;
    assert!(second.is_empty(), "{second:?}");

    let ended = now + 90_000;
    end_session_at(&world, 0, ended).await;
    let settling = served.heat.tick("b", ended + SETTLE_MS - 1).await;
    assert!(settling.is_empty(), "{settling:?}");
    let third = served.heat.tick("b", ended + SETTLE_MS).await;
    assert_eq!(third.len(), 1, "{third:?}");
    let summary = &third[0].1;
    assert_eq!(summary.error, None, "{summary:?}");
    assert!(summary.fresh, "{summary:?}");
    assert_eq!(summary.promoted, 1, "{summary:?}");
    assert_eq!(only(&world).await["seen_count"], 2);
    let row = served
        .store
        .reader()
        .heat_evaluation(&key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.run_ms, Some(ended), "{row:?}");

    let fourth = served.heat.tick("b", ended + SETTLE_MS + 60_000).await;
    assert!(fourth.is_empty(), "{fourth:?}");
    world.close().await;
}

/// #249: a sighting is left out of `heat.list` unless `sightings` is asked, and is then listed
/// as `sighting` (never `open`); `waiting` counts it either way; `heat.dismiss` and `heat.land`
/// still refuse it. Each repository asked has its last evaluation: `beta` evaluated, `alpha`
/// never, then with the error of a failed try (`mutant_heat_list_sightings_unasked` lists it
/// unasked).
#[tokio::test]
async fn a_sighting_is_listed_only_when_asked_for_and_is_counted_either_way() {
    use bosun_api::rpc::code;

    let world = World::new().await;
    seed_b(&world).await;
    let before = crate::overview::now_ms();
    let first = evaluate(&world, "b").await;
    assert_eq!(first["sightings"], 1, "{first}");

    let unasked = world.ok("heat.list", json!({"identity": "b"})).await;
    assert_eq!(unasked["proposals"], json!([]), "{unasked}");
    assert_eq!(unasked["waiting"], 1, "{unasked}");
    let all = world
        .ok("heat.list", json!({"identity": "b", "all": true}))
        .await;
    assert_eq!(all["proposals"], json!([]), "{all}");
    assert_eq!(all["waiting"], 1, "{all}");
    let evaluations = unasked["evaluations"].as_array().unwrap();
    assert_eq!(evaluations.len(), 1, "{unasked}");
    assert_eq!(evaluations[0]["repo"]["name"], "beta", "{unasked}");
    assert!(
        evaluations[0]["at_ms"].as_i64().unwrap() >= before,
        "{unasked}"
    );
    assert_eq!(evaluations[0]["error"], Value::Null, "{unasked}");
    assert!(evaluations[0]["took_ms"].is_i64(), "{unasked}");

    let asked = world
        .ok("heat.list", json!({"identity": "b", "sightings": true}))
        .await;
    assert_eq!(asked["waiting"], 1, "{asked}");
    let listed = asked["proposals"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{asked}");
    assert_eq!(listed[0]["state"], "sighting", "{asked}");
    assert_eq!(listed[0]["seen_count"], 1, "{asked}");
    let key = listed[0]["key"].as_str().unwrap().to_owned();
    for (method, extra) in [
        ("heat.dismiss", json!({"reason": "synthetic"})),
        ("heat.land", json!({"sha": "abcdef1"})),
    ] {
        let mut params = json!({"operator": crate::notify_tests::TOKEN, "identity": "b",
                                "key": key});
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        assert_eq!(
            world.refused(method, params).await,
            i64::from(code::INVALID_PARAMS),
            "{method}"
        );
    }

    // `alpha` was never evaluated, then its try failed.
    let a = world.ok("heat.list", json!({"identity": "a"})).await;
    assert_eq!(a["waiting"], 0, "{a}");
    assert_eq!(a["evaluations"][0]["repo"]["name"], "alpha", "{a}");
    assert_eq!(a["evaluations"][0].get("at_ms"), None, "{a}");
    let alpha = world.state.identities["a"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    world.state.identities["a"]
        .store
        .writer()
        .write(vec![Write::HeatEvaluationFailed {
            repo: alpha,
            at_ms: before,
            error: "synthetic failure".to_owned(),
        }])
        .await
        .unwrap();
    let a = world
        .ok("heat.list", json!({"identity": "a", "repo": "alpha"}))
        .await;
    assert_eq!(a["evaluations"][0]["error"], "synthetic failure", "{a}");
    assert_eq!(a["evaluations"][0]["tried_ms"], before, "{a}");
    assert_eq!(a["evaluations"][0].get("at_ms"), None, "{a}");

    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["promoted"], 1, "{second}");
    let after = world
        .ok("heat.list", json!({"identity": "b", "sightings": true}))
        .await;
    assert_eq!(after["waiting"], 0, "{after}");
    assert_eq!(after["proposals"][0]["state"], "open", "{after}");
    world.close().await;
}

/// Runs git in `dir` with a synthetic identity of its own.
fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Synthetic",
            "-c",
            "user.email=synthetic@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// #249: `beta` is a git repository that tracks `src/Big.rs`: the sighting of `src/big.rs`
/// is listed by the tracked name (under the Windows style, whose key is lower case, with its
/// case; under the Unix style the file read is another one, so the key with `/`), while the
/// stored subject stays the canonical key.
#[tokio::test]
async fn a_file_subject_is_listed_with_its_tracked_name() {
    let world = World::new().await;
    let root = world.state.identities["b"].repos.snapshot().list[0]
        .1
        .path
        .clone();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src").join("Big.rs"), "fn synthetic_big() {}\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "--all"]);
    git(&root, &["commit", "-q", "-m", "Start"]);
    seed_b(&world).await;
    let first = evaluate(&world, "b").await;
    assert_eq!(first["sightings"], 1, "{first}");

    let key = world.state.identities["b"].repos.snapshot().list[0]
        .1
        .key
        .clone();
    let style = style_of(&key);
    let expected = match style {
        bosun_core::PathStyle::Windows => "src/Big.rs",
        bosun_core::PathStyle::Unix => "src/big.rs",
    };
    let asked = world
        .ok("heat.list", json!({"identity": "b", "sightings": true}))
        .await;
    let listed = &asked["proposals"][0];
    assert_eq!(listed["subject_kind"], "file", "{asked}");
    assert_eq!(listed["subject"], expected, "{asked}");

    let rows = world.state.identities["b"]
        .store
        .reader()
        .proposals(Some(&key))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].subject,
        canonical_path("src/big.rs", style),
        "{rows:?}"
    );

    end_session(&world, 0).await;
    let second = evaluate(&world, "b").await;
    assert_eq!(second["promoted"], 1, "{second}");
    assert_eq!(only(&world).await["subject"], expected);
    world.close().await;
}

/// The key of the `n`th seeded proposal: 16 lower-case hex digits.
fn seeded_key(n: u64) -> String {
    format!("{:016x}", 0x2520_0000_0000_0000_u64 + n)
}

/// Opens proposal `n` of `identity`'s repository `index` at `at_ms` straight in the store, with
/// impact `impact`; with `promoted`, one more evaluation sees it, so it is a proposal, not a
/// sighting. Its key.
async fn seed_proposal(
    world: &World,
    identity: &str,
    index: usize,
    n: u64,
    impact: Option<u64>,
    promoted: bool,
    at_ms: i64,
) -> String {
    use bosun_core::proposal::SubjectKind;

    let served = &world.state.identities[identity];
    let repo = served.repos.snapshot().list[index].1.key.clone();
    let key = seeded_key(n);
    let mut writes = vec![Write::ProposalOpened(bosun_store::NewProposal {
        key: key.clone(),
        repo,
        provider: "claude".to_owned(),
        detector: "file_read_across_runs".to_owned(),
        detector_version: 1,
        remedy: "split_file".to_owned(),
        subject_kind: SubjectKind::File,
        subject: format!("src/f{n}.rs"),
        metric: "file_read_sessions".to_owned(),
        unit: "sessions".to_owned(),
        estimate: false,
        baseline_value: Some(6),
        threshold: 5,
        target_value: Some(2),
        window: Some((at_ms - 14 * DAY, at_ms)),
        sample: 10,
        guard: None,
        impact_eqv_estimate: impact,
        params_json: "{}".to_owned(),
        evidence_json: format!(r#"["session s-{n} read src/f{n}.rs"]"#),
        at_ms,
    })];
    if promoted {
        writes.push(Write::ProposalSeen {
            key: key.clone(),
            at_ms: at_ms + 1,
        });
    }
    served.store.writer().write(writes).await.unwrap();
    key
}

/// The cards of repository `repo`'s local-file board.
fn cards(world: &World, repo: &str) -> Vec<bosun_queue::Card> {
    use bosun_queue::Queue;

    let path = world.dir.path().join(format!("{repo}-board.toml"));
    bosun_queue::LocalFile::new(&path).poll(None).unwrap().cards
}

/// `identity`'s stored row of proposal `key`.
async fn row(world: &World, identity: &str, key: &str) -> bosun_store::ProposalRow {
    world.state.identities[identity]
        .store
        .reader()
        .proposal(key)
        .await
        .unwrap()
        .unwrap()
}

/// Whether `body` has the line `Proposal: <key>`.
fn names(body: &str, key: &str) -> bool {
    let line = format!("Proposal: {key}");
    body.lines().any(|l| l == line)
}

/// #252: a proposal of a repository that opted in becomes one draft card in Backlog on its
/// board, naming it, and the row is `published` with the card's key; a sighting gets none, and
/// a second pass writes nothing (`mutant_heat_publish_sighting` takes the sighting too, a
/// second card; `mutant_heat_publish_published_again` takes the published row again, which the
/// store refuses).
#[tokio::test]
async fn a_promoted_proposal_becomes_one_draft_in_backlog_and_a_sighting_none() {
    use bosun_core::proposal::ProposalState;

    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    let proposal = seed_proposal(&world, "b", 0, 1, Some(100), true, now - DAY).await;
    let sighting = seed_proposal(&world, "b", 0, 2, Some(900), false, now - DAY).await;
    let heat = &world.state.identities["b"].heat;

    assert_eq!(heat.publish("beta", now, false).await, Ok(1));
    let cards = cards(&world, "beta");
    assert_eq!(cards.len(), 1, "{}", world.board("beta"));
    let card = &cards[0];
    assert!(card.draft, "{card:?}");
    assert_eq!(card.column, bosun_queue::Column::Backlog, "{card:?}");
    assert!(names(&card.body, &proposal), "{}", card.body);
    assert!(
        card.title.starts_with("Heat: split_file for src/f1.rs"),
        "{card:?}"
    );

    let published = row(&world, "b", &proposal).await;
    assert_eq!(published.state, ProposalState::Published, "{published:?}");
    assert_eq!(published.card_key.as_deref(), Some("#1"), "{published:?}");
    assert_eq!(published.issue_number, Some(1), "{published:?}");
    assert_eq!(published.published_ms, Some(now), "{published:?}");
    let seen_once = row(&world, "b", &sighting).await;
    assert_eq!(seen_once.state, ProposalState::Open, "{seen_once:?}");
    assert_eq!(seen_once.card_key, None, "{seen_once:?}");

    let before = world.board("beta");
    assert_eq!(heat.publish("beta", now + 60_000, false).await, Ok(0));
    assert_eq!(world.board("beta"), before);
    world.close().await;
}

/// #402: a persisted B1 proposal uses the corrected wording when it is published. Reloading
/// the same observation preserves the stored proposal and its draft.
#[tokio::test]
async fn a_reloaded_budget_stop_uses_budget_remedy_in_one_draft() {
    use bosun_heat::{BUDGET_STOPS, BudgetEvidence, Evidence, Finding, reconcile, reconcile_fresh};

    let mut world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    let served = &world.state.identities["b"];
    let repo = served.repos.snapshot().list[0].1.key.clone();
    let finding = Finding {
        detector: BUDGET_STOPS,
        repo,
        provider: "claude".to_owned(),
        subject_kind: "repo",
        subject: ".".to_owned(),
        value: 2,
        threshold: 2,
        target: 0,
        sample: 5,
        sample_unit: "item",
        window_from_ms: now - 14 * DAY,
        window_to_ms: now,
        impact_bytes: 0,
        impact_eqv_estimate: None,
        evidence: Evidence::Budget(BudgetEvidence {
            items: vec!["beta#4".to_owned(), "beta#6".to_owned()],
            items_total: 2,
        }),
    };
    let findings = [finding];
    let mut first = reconcile(&findings, &[], now);
    let [Write::ProposalOpened(previous)] = first.writes.as_mut_slice() else {
        panic!("{:?}", first.writes);
    };
    previous.detector_version = 1;
    previous.remedy = "faster_verdict".to_owned();
    let key = previous.key.clone();
    first.writes.push(Write::ProposalSeen {
        key: key.clone(),
        at_ms: now + 1,
    });
    served.store.writer().write(first.writes).await.unwrap();
    world.restart().await;

    let legacy = row(&world, "b", &key).await;
    let listed = only(&world).await;
    assert_eq!(listed["key"], key);
    assert_eq!(listed["remedy"], "review_budget_stop");
    assert_eq!(legacy.remedy, "faster_verdict");
    assert_eq!(legacy.detector_version, 1);

    let heat = &world.state.identities["b"].heat;
    assert_eq!(heat.publish("beta", now + 2, false).await, Ok(1));
    let drafts = cards(&world, "beta");
    assert_eq!(drafts.len(), 1);
    let draft = &drafts[0];
    assert!(draft.draft && names(&draft.body, &key));
    assert!(draft.title.contains("review_budget_stop"), "{draft:?}");
    assert!(
        draft.body.contains(
            "Inspect the budget-stop evidence and review the scope of the stopped cards."
        )
    );
    assert!(draft.body.contains("2 items stopped by their budget"));
    assert!(!draft.body.contains("faster_verdict"), "{draft:?}");

    world.restart().await;
    let published = row(&world, "b", &key).await;
    assert_eq!(published.evidence_json, legacy.evidence_json);
    let repeat = reconcile_fresh(&findings, &[published], now + 3, false);
    assert!(repeat.writes.is_empty(), "{:?}", repeat.writes);
    let heat = &world.state.identities["b"].heat;
    assert_eq!(heat.publish("beta", now + 3, false).await, Ok(0));
    assert_eq!(cards(&world, "beta").len(), 1);
    world.close().await;
}

/// #252: at most three drafts per repository in any 24 hours, counted from the stored
/// publication times: the three highest impacts first, none an hour later, the other two once
/// the first three are more than a day old (`mutant_heat_publish_no_rate_limit`).
#[tokio::test]
async fn publishing_stops_at_three_a_day_per_repository() {
    use bosun_core::proposal::ProposalState::{Open, Published};

    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    let mut keys = Vec::new();
    for (n, impact) in [(1, 10), (2, 50), (3, 30), (4, 40), (5, 20)] {
        keys.push(seed_proposal(&world, "b", 0, n, Some(impact), true, now - DAY).await);
    }
    let heat = &world.state.identities["b"].heat;

    assert_eq!(heat.publish("beta", now, false).await, Ok(3));
    let mut states = Vec::new();
    for key in &keys {
        states.push(row(&world, "b", key).await.state);
    }
    assert_eq!(states, [Open, Published, Published, Published, Open]);
    assert_eq!(cards(&world, "beta").len(), 3);

    let hour = 60 * 60 * 1000;
    assert_eq!(heat.publish("beta", now + hour, false).await, Ok(0));
    assert_eq!(cards(&world, "beta").len(), 3);

    // The window is inclusive: a day and a millisecond after, the first three are out of it.
    assert_eq!(heat.publish("beta", now + DAY + 1, false).await, Ok(2));
    assert_eq!(cards(&world, "beta").len(), 5);
    for key in &keys {
        assert_eq!(row(&world, "b", key).await.state, Published, "{key}");
    }
    world.close().await;
}

/// #252: a repository without `publish_proposals` gets no draft and its proposals stay open
/// (`mutant_heat_publish_ignores_opt_in`).
#[tokio::test]
async fn a_repository_without_the_opt_in_gets_no_draft() {
    use bosun_core::proposal::ProposalState;

    let world = World::with_boards(&[("b", &[("beta", Some(false))])]).await;
    let now = crate::overview::now_ms();
    let key = seed_proposal(&world, "b", 0, 1, Some(100), true, now - DAY).await;
    let heat = &world.state.identities["b"].heat;
    assert_eq!(heat.publish("beta", now, false).await, Ok(0));
    assert_eq!(world.board("beta"), "");
    assert_eq!(row(&world, "b", &key).await.state, ProposalState::Open);
    world.close().await;
}

/// #252, #2: a proposal reaches only the board of its own repository, of its own identity:
/// `b`'s passes put `beta`'s proposal on `beta`'s board and `gamma`'s on `gamma`'s, and `a`'s
/// `alpha` gets nothing (`mutant_heat_publish_any_repo` reads every repository's proposals of
/// the identity).
#[tokio::test]
async fn a_proposal_is_published_only_to_the_board_of_its_own_repository_and_identity() {
    let world = World::with_boards(&[
        ("a", &[("alpha", Some(true))]),
        ("b", &[("beta", Some(true)), ("gamma", Some(true))]),
    ])
    .await;
    let now = crate::overview::now_ms();
    let beta = seed_proposal(&world, "b", 0, 1, Some(100), true, now - DAY).await;
    let gamma = seed_proposal(&world, "b", 1, 2, Some(100), true, now - DAY).await;
    let b = &world.state.identities["b"].heat;
    assert_eq!(b.publish("beta", now, false).await, Ok(1));
    assert_eq!(b.publish("gamma", now, false).await, Ok(1));
    let a = &world.state.identities["a"].heat;
    assert_eq!(a.publish("alpha", now, false).await, Ok(0));

    for (repo, own, other) in [("beta", &beta, &gamma), ("gamma", &gamma, &beta)] {
        let cards = cards(&world, repo);
        assert_eq!(cards.len(), 1, "{repo}: {}", world.board(repo));
        assert!(names(&cards[0].body, own), "{repo}: {}", cards[0].body);
        assert!(!world.board(repo).contains(other.as_str()), "{repo}");
    }
    assert_eq!(world.board("alpha"), "");
    world.close().await;
}

/// #252: while the kill switch is thrown nothing is written to the board and the proposal stays
/// open; once released, it is published (`mutant_heat_publish_during_kill_switch`).
#[tokio::test]
async fn the_kill_switch_holds_publishing() {
    use bosun_core::proposal::ProposalState;

    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    let key = seed_proposal(&world, "b", 0, 1, Some(100), true, now - DAY).await;
    let heat = &world.state.identities["b"].heat;
    assert_eq!(heat.publish("beta", now, true).await, Ok(0));
    assert_eq!(world.board("beta"), "");
    assert_eq!(row(&world, "b", &key).await.state, ProposalState::Open);

    assert_eq!(heat.publish("beta", now + 1, false).await, Ok(1));
    assert_eq!(row(&world, "b", &key).await.state, ProposalState::Published);
    assert_eq!(cards(&world, "beta").len(), 1);
    world.close().await;
}

/// #252: the timer publishes right after the evaluation that promoted a sighting, in the same
/// tick: nothing at the tick that only sighted it, one draft at the tick that promoted it
/// (`mutant_heat_tick_never_publishes`).
#[tokio::test]
async fn a_tick_publishes_what_its_evaluation_promoted() {
    use bosun_core::proposal::ProposalState;
    use bosun_heat::SETTLE_MS;

    let world =
        World::with_boards(&[("a", &[("alpha", None)]), ("b", &[("beta", Some(true))])]).await;
    seed_b(&world).await;
    let served = &world.state.identities["b"];
    let now = crate::overview::now_ms();

    let first = served.heat.tick("b", now).await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].1.sightings, 1, "{first:?}");
    assert_eq!(world.board("beta"), "");

    let ended = now + 90_000;
    end_session_at(&world, 0, ended).await;
    let second = served.heat.tick("b", ended + SETTLE_MS).await;
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].1.error, None, "{second:?}");
    assert_eq!(second[0].1.promoted, 1, "{second:?}");

    let key = only(&world).await["key"].as_str().unwrap().to_owned();
    let cards = cards(&world, "beta");
    assert_eq!(cards.len(), 1, "{}", world.board("beta"));
    assert!(cards[0].draft, "{:?}", cards[0]);
    assert!(names(&cards[0].body, &key), "{}", cards[0].body);
    let published = row(&world, "b", &key).await;
    assert_eq!(published.state, ProposalState::Published, "{published:?}");
    assert_eq!(published.published_ms, Some(ended + SETTLE_MS));
    world.close().await;
}

#[tokio::test]
async fn slow_attempt_steps_become_a_draft_with_their_expected_saving() {
    use bosun_core::proposal::SubjectKind;
    use bosun_heat::SETTLE_MS;
    use bosun_store::{AttemptTiming, StepSum};

    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let served = &world.state.identities["b"];
    let repo = served.repos.snapshot().list[0].1.key.clone();
    let now = crate::overview::now_ms();
    let start = now - DAY;
    let mut writes = Vec::new();
    for n in 1..=5 {
        let item = Item::new(ItemId::new(format!("beta#{n}")));
        let claimed = step(&item, &Event::Claim, &Ctx::at(start)).unwrap();
        let running = step(&claimed.item, &Event::ClaimConfirmed, &Ctx::at(start + 1)).unwrap();
        writes.extend([
            Write::Item(NewItem {
                item: item.id.clone(),
                name: "beta".to_owned(),
                repo: repo.clone(),
                card_key: Some(n.to_string()),
                at_ms: start,
            }),
            Write::Transition {
                stepped: claimed,
                at_ms: start,
            },
            Write::Transition {
                stepped: running,
                at_ms: start + 1,
            },
            Write::Run(RunStart {
                item: item.id.clone(),
                attempt: 1,
                spawn: 1,
                mode: SpawnMode::Fresh,
                provider: "claude".to_owned(),
                session_key: session(n),
                started_ms: start + 2,
                start_sha: None,
                effort: None,
                preset: None,
            }),
            Write::AttemptTiming(AttemptTiming {
                item: item.id,
                attempt: 1,
                total_ms: 300_000,
                at_ms: start + 300_000,
                steps: vec![StepSum {
                    step: "worktree close".to_owned(),
                    nested: false,
                    spans: 1,
                    elapsed_ms: 16_000,
                    git: 0,
                }],
            }),
        ]);
    }
    served.store.writer().write(writes).await.unwrap();

    let first = served.heat.tick("b", now).await;
    assert_eq!(first[0].1.sightings, 1, "{first:?}");
    end_session_at(&world, 0, now).await;
    let second = served.heat.tick("b", now + SETTLE_MS).await;
    assert_eq!(second[0].1.promoted, 1, "{second:?}");

    let listed = only(&world).await;
    let stored = row(&world, "b", listed["key"].as_str().unwrap()).await;
    assert_eq!(stored.subject_kind, SubjectKind::Step);
    assert_eq!(
        (stored.baseline_value, stored.target_value, stored.sample),
        (16_000, 8_000, 5)
    );
    let cards = cards(&world, "beta");
    assert_eq!(cards.len(), 1, "{}", world.board("beta"));
    assert!(
        cards[0]
            .body
            .contains("- Expected saving: 40s over the window's 5 attempts")
    );
    world.close().await;
}

/// Creates a card on repository `repo`'s local-file board, as the planner would; its number.
fn add_card(world: &World, repo: &str, title: &str) -> u64 {
    use bosun_queue::Queue;

    let path = world.dir.path().join(format!("{repo}-board.toml"));
    let draft = bosun_queue::LocalFile::new(&path)
        .create_draft(
            &format!("test:{}", title.replace(' ', "-")),
            title,
            "A synthetic card.",
        )
        .unwrap();
    draft.item.unwrap().0
}

/// Records in `identity`'s store that item `<repo>#<n>` exists (its card `n`), that proposal
/// `key` landed by it a day before `now`, and that its follow-up measured `moved`.
async fn land_and_measure(
    world: &World,
    identity: &str,
    index: usize,
    n: u64,
    key: &str,
    now: i64,
) {
    use bosun_core::proposal::{FollowupOutcome, LandedHow};
    use bosun_store::ProposalStep;

    let served = &world.state.identities[identity];
    let (name, repo) = &served.repos.snapshot().list[index].clone();
    let item = ItemId::new(format!("{name}#{n}"));
    let step = |step: ProposalStep, at_ms: i64| Write::ProposalStep {
        key: key.to_owned(),
        step,
        at_ms,
    };
    served
        .store
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: item.clone(),
                name: name.clone(),
                repo: repo.key.clone(),
                card_key: Some(n.to_string()),
                at_ms: now - 2 * DAY,
            }),
            step(
                ProposalStep::Landed {
                    item: Some(item),
                    sha: None,
                    how: LandedHow::Item,
                    landed_ms: now - DAY,
                    followup_due_ms: now - DAY / 2,
                },
                now - DAY,
            ),
            step(
                ProposalStep::Measured {
                    after_value: Some(4),
                    after_sample: 8,
                    guard: None,
                    params_json: None,
                    outcome: FollowupOutcome::Moved,
                },
                now - DAY / 2,
            ),
        ])
        .await
        .unwrap();
}

/// The comments of card `n` of repository `repo`'s board, by key and body.
fn comments(world: &World, repo: &str, n: u64) -> Vec<(Option<String>, String)> {
    cards(world, repo)
        .into_iter()
        .find(|c| c.id == bosun_queue::ItemId(n))
        .unwrap_or_else(|| panic!("no card #{n} on {repo}: {}", world.board(repo)))
        .comments
        .into_iter()
        .map(|c| (c.key, c.body))
        .collect()
}

/// #275: a measured proposal whose remedy landed by item `beta#2` gets one follow-up comment,
/// keyed by the proposal, on that item's card and not on its own draft, and the row records it;
/// a second pass posts nothing more, and the kill switch holds the pass
/// (`mutant_heat_followup_posted_twice` takes the posted row again).
#[tokio::test]
async fn a_measured_proposal_gets_one_follow_up_comment_on_its_issue() {
    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    let key = seed_proposal(&world, "b", 0, 1, Some(100), true, now - 3 * DAY).await;
    let heat = &world.state.identities["b"].heat;
    assert_eq!(heat.publish("beta", now - 3 * DAY, false).await, Ok(1));
    assert_eq!(add_card(&world, "beta", "Split src/f1.rs"), 2);
    land_and_measure(&world, "b", 0, 2, &key, now).await;

    let before = world.board("beta");
    assert_eq!(heat.post_followups("beta", now, true).await, Ok(0));
    assert_eq!(world.board("beta"), before);
    assert_eq!(row(&world, "b", &key).await.followup_posted_ms, None);

    assert_eq!(heat.post_followups("beta", now, false).await, Ok(1));
    let on_item = comments(&world, "beta", 2);
    assert_eq!(on_item.len(), 1, "{}", world.board("beta"));
    let (comment_key, body) = &on_item[0];
    assert_eq!(
        comment_key.as_deref(),
        Some(format!("followup:{key}").as_str())
    );
    assert!(body.contains("- Outcome: moved"), "{body}");
    assert!(body.contains("(item `beta#2`)"), "{body}");
    assert_eq!(comments(&world, "beta", 1), []);
    assert_eq!(row(&world, "b", &key).await.followup_posted_ms, Some(now));

    let after = world.board("beta");
    assert_eq!(
        heat.post_followups("beta", now + 60_000, false).await,
        Ok(0)
    );
    assert_eq!(world.board("beta"), after);
    assert_eq!(row(&world, "b", &key).await.followup_posted_ms, Some(now));
    world.close().await;
}

/// #275, #2: a follow-up reaches only the board of its proposal's own repository, of its own
/// identity: `gamma`'s pass posts nothing for `beta`'s proposal, `beta`'s posts it on `beta`'s
/// `#1`, and `a`'s `alpha` gets nothing (`mutant_heat_followup_any_repo` reads every
/// repository's proposals of the identity).
#[tokio::test]
async fn a_follow_up_goes_only_to_its_own_repository_board() {
    let world = World::with_boards(&[
        ("a", &[("alpha", Some(true))]),
        ("b", &[("beta", Some(true)), ("gamma", Some(true))]),
    ])
    .await;
    let now = crate::overview::now_ms();
    for repo in ["alpha", "beta", "gamma"] {
        assert_eq!(add_card(&world, repo, "A card"), 1);
    }
    let key = seed_proposal(&world, "b", 0, 1, Some(100), true, now - 3 * DAY).await;
    land_and_measure(&world, "b", 0, 1, &key, now).await;
    let b = &world.state.identities["b"].heat;
    let a = &world.state.identities["a"].heat;

    assert_eq!(b.post_followups("gamma", now, false).await, Ok(0));
    assert_eq!(comments(&world, "gamma", 1), []);
    assert_eq!(row(&world, "b", &key).await.followup_posted_ms, None);
    assert_eq!(a.post_followups("alpha", now, false).await, Ok(0));

    assert_eq!(b.post_followups("beta", now, false).await, Ok(1));
    let on_beta = comments(&world, "beta", 1);
    assert_eq!(on_beta.len(), 1, "{}", world.board("beta"));
    assert_eq!(
        on_beta[0].0.as_deref(),
        Some(format!("followup:{key}").as_str())
    );
    assert_eq!(comments(&world, "gamma", 1), []);
    assert_eq!(comments(&world, "alpha", 1), []);
    world.close().await;
}

/// #284: a follow-up whose target fails (item `beta#9` has no card: its issue was deleted) is
/// skipped and stays unposted, while the newer one is posted; a second pass retries it, still
/// unposted (`mutant_heat_followup_failure_ends_pass` ends the pass at the first failure, so the
/// older row holds the newer one for ever).
#[tokio::test]
async fn a_follow_up_whose_issue_is_gone_does_not_hold_the_newer_ones() {
    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let now = crate::overview::now_ms();
    assert_eq!(add_card(&world, "beta", "A card"), 1);
    let key1 = seed_proposal(&world, "b", 0, 1, Some(100), true, now - 4 * DAY).await;
    let key2 = seed_proposal(&world, "b", 0, 2, Some(100), true, now - 3 * DAY).await;
    land_and_measure(&world, "b", 0, 9, &key1, now - DAY).await;
    land_and_measure(&world, "b", 0, 1, &key2, now).await;
    let heat = &world.state.identities["b"].heat;

    assert_eq!(heat.post_followups("beta", now, false).await, Ok(1));
    let on_card = comments(&world, "beta", 1);
    assert_eq!(on_card.len(), 1, "{}", world.board("beta"));
    assert_eq!(
        on_card[0].0.as_deref(),
        Some(format!("followup:{key2}").as_str())
    );
    assert_eq!(row(&world, "b", &key1).await.followup_posted_ms, None);
    assert_eq!(row(&world, "b", &key2).await.followup_posted_ms, Some(now));

    assert_eq!(
        heat.post_followups("beta", now + 60_000, false).await,
        Ok(0)
    );
    assert_eq!(row(&world, "b", &key1).await.followup_posted_ms, None);
    world.close().await;
}

/// #284: a follow-up's failure is said once per text and proposal, and again after its row was
/// posted (`mutant_heat_followup_failure_said_every_pass` says it at every pass).
#[tokio::test]
async fn a_follow_up_failure_is_said_once_per_text() {
    let world = World::with_boards(&[("b", &[("beta", Some(true))])]).await;
    let heat = &world.state.identities["b"].heat;
    assert!(heat.followup_failed("k", "a"));
    assert!(!heat.followup_failed("k", "a"));
    assert!(heat.followup_failed("k", "b"));
    assert!(heat.followup_failed("other", "b"));
    assert!(!heat.followup_failed("other", "b"));
    heat.followup_posted("k");
    assert!(heat.followup_failed("k", "b"));
    assert!(!heat.followup_failed("other", "b"));
    world.close().await;
}
