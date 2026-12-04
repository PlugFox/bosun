//! A selected web overview reports scheduler, model and verification observations.

use bosun_api::CurrentBatchCheckState;
use bosun_core::{Ctx, Event, Exit, Item, ItemId, RunResult, SpawnMode, step};
use bosun_git::Git;
use bosun_store::{
    BatchCheckCommit, BatchCheckOutcome, NewItem, RunStart, VerdictEnd, VerdictStart, Write,
};

use super::*;
use crate::view_tests::batch_check::fixture_commit;

async fn seed_running_attempt(world: &World) {
    let start = 1_700_000_000_000;
    let item = ItemId::new("alpha#8");
    let claim = step(&Item::new(item.clone()), &Event::Claim, &Ctx::at(start)).unwrap();
    let running = step(&claim.item, &Event::ClaimConfirmed, &Ctx::at(start)).unwrap();
    let repo = &world.config().repos["alpha"];
    let mut writes = vec![
        Write::Item(NewItem {
            item: item.clone(),
            name: "alpha".to_owned(),
            repo: repo.key.clone(),
            card_key: Some("8".to_owned()),
            at_ms: start,
        }),
        Write::Transition {
            stepped: claim,
            at_ms: start,
        },
        Write::Transition {
            stepped: running,
            at_ms: start,
        },
        Write::Run(RunStart {
            item: item.clone(),
            attempt: 1,
            spawn: 1,
            mode: SpawnMode::Fresh,
            provider: "codex".to_owned(),
            session_key: "synthetic-local-key".to_owned(),
            started_ms: start,
            start_sha: None,
            effort: None,
            preset: None,
        }),
        Write::RunProviderSession {
            item,
            attempt: 1,
            spawn: 1,
            provider_session: "synthetic-progress".to_owned(),
        },
    ];
    for (number, session, model, agent, time) in [
        (1, "synthetic-progress", "observed-model", None, start + 1),
        (
            2,
            "synthetic-progress",
            "subagent-model",
            Some("agent"),
            start + 2,
        ),
        (3, "another-session", "unrelated-model", None, start + 3),
        (4, "synthetic-progress", "earlier-model", None, start - 1),
    ] {
        let mut messages = crate::view_tests::message(number, session, time, 10, 0);
        if let Write::SourceFile(file) = &mut messages[0] {
            file.provider = "codex".to_owned();
        }
        if let Write::Message { message, .. } = &mut messages[1] {
            message.provider = "codex".to_owned();
            message.model = model.to_owned();
            message.origin.window.agent_id = agent.map(str::to_owned);
            message.usage.raw = json!({"synthetic-transcript": "not-for-the-dashboard"});
        }
        writes.extend(messages);
    }
    world.state.identities["a"]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
}

#[tokio::test]
async fn progress_observations_stay_with_the_selected_repo_and_identity() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    seed_running_attempt(&world).await;
    let control = world.state.control.clone();
    let held = control.slot_join("a", "alpha", 0, 1);
    held.recovered(1);
    let waiting = control.slot_join("a", "gamma", 0, 1);
    assert!(!waiting.take_for(0, 1, 19));
    waiting.polled(0, 1, true);

    with_server(world, async |addr, token| {
        let headers = auth(addr, token);
        let empty_batch = json!({"enabled": false, "current_commit": null, "check": null,
            "last_attempt": null, "last_successful_commit": null});
        for (params, progress) in [
            (json!({"identity": "a"}), None),
            (json!({"identity": "a", "progress_repo": "beta"}), None),
            (json!({"identity": "b", "progress_repo": "alpha"}), None),
            (
                json!({"identity": "a", "progress_repo": "alpha"}),
                Some(
                    json!({"repo": "alpha", "model": "observed-model", "next_ready": null,
                    "ready_wait": {"reason": "active", "candidate": null, "dependencies": [], "valid_for_ms": null},
                    "queue_control": {"identity": "a", "repo": "alpha", "paused": false, "identity_paused": false},
                    "recent_verifications": [], "batch_verification": empty_batch}),
                ),
            ),
            (
                json!({"identity": "a", "progress_repo": "gamma"}),
                Some(json!({"repo": "gamma", "model": null, "next_ready": 19,
                    "ready_wait": {"reason": "unavailable", "candidate": null, "dependencies": [], "valid_for_ms": null},
                    "queue_control": {"identity": "a", "repo": "gamma", "paused": false, "identity_paused": false},
                    "recent_verifications": [], "batch_verification": empty_batch})),
            ),
        ] {
            let reply =
                rpc_response(&post(addr, "/rpc", &headers, &call("status.overview", params)).await);
            let result = reply.get("result").expect("overview result");
            assert_eq!(result.get("progress"), progress.as_ref());
            assert!(!result.to_string().contains("not-for-the-dashboard"));
        }
        control.pause("a", Some("gamma"));
        let paused = call(
            "status.overview",
            json!({"identity": "a", "progress_repo": "gamma"}),
        );
        let reply = rpc_response(&post(addr, "/rpc", &headers, &paused).await);
        assert_eq!(
            reply["result"]["progress"],
            json!({"repo": "gamma", "model": null, "next_ready": null,
                "ready_wait": {"reason": "manual_pause", "candidate": null, "dependencies": [], "valid_for_ms": null},
                "queue_control": {"identity": "a", "repo": "gamma", "paused": true, "identity_paused": false, "hold": "pause"},
                "recent_verifications": [], "batch_verification": empty_batch})
        );
    })
    .await;
}

const VERIFICATION_TIME: i64 = 1_700_000_001_000;

async fn seed_batch_attempts(world: &World, old: &str, failed: &str) {
    let writer = world.state.identities["a"].store.writer();
    for (sha, outcome, at) in [
        (old, BatchCheckOutcome::Passed, VERIFICATION_TIME),
        (
            failed,
            BatchCheckOutcome::Failed { exit_code: Some(3) },
            VERIFICATION_TIME + 10_000,
        ),
    ] {
        let commit = BatchCheckCommit::parse(sha).unwrap();
        let attempt = writer
            .queue_batch_check("alpha", &commit, at)
            .await
            .unwrap()
            .unwrap();
        assert!(
            writer
                .start_batch_check(&attempt, at + 1_000)
                .await
                .unwrap()
        );
        assert!(
            writer
                .finish_batch_check(&attempt, at + 4_000, outcome, "private fixture output")
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn progress_uses_the_background_tip_observation_and_exact_batch_history() {
    let worktrees = tempfile::tempdir().unwrap();
    let world = World::with_repos(
        &format!(
            "[repo.alpha.post_batch]\ncommand = 'private fixture command'\n\
             [repo.alpha.worktree]\nroot = '{}'\n[repo.alpha.landing]\ntarget = 'checked'\n",
            worktrees.path().display(),
        ),
        true,
        &[("alpha", "a"), ("gamma", "a"), ("beta", "b")],
    )
    .await;
    let git = Git::new(&world.config().repos["alpha"].path);
    git.run(
        &["init", "--quiet", "--template=", "--initial-branch=main"],
        None,
    )
    .unwrap();
    let old = fixture_commit(&git, "Old pass");
    let failed = fixture_commit(&git, "Failed target");
    let unchecked = fixture_commit(&git, "Unchecked checkout HEAD");
    git.run(&["branch", "checked", &failed], None).unwrap();
    seed_batch_attempts(&world, &old, &failed).await;

    let mut disabled = world.config();
    disabled.repos.get_mut("alpha").unwrap().post_batch = None;
    world.reload(disabled).await;
    let result = crate::web::read(
        &world.state,
        "status.overview",
        json!({"identity": "a", "progress_repo": "alpha"}),
    )
    .await
    .unwrap();
    assert_eq!(result["progress"]["batch_verification"]["enabled"], false);
    let native = world
        .ok(
            method::StatusBatchCheckCurrent::NAME,
            json!({"identity": "a", "repo": "alpha"}),
        )
        .await;
    assert_eq!(native["state"], json!(CurrentBatchCheckState::Disabled));
    world.reload(world.config()).await;

    let config = world.config();
    let state = Arc::new(world.state);
    let observe_tip = || {
        state.identities["a"]
            .commits
            .observe_tip("alpha", &config.repos["alpha"])
    };
    observe_tip().await;
    with_rpc_server(&state, config.clone(), async |addr, token| {
        let headers = auth(addr, token);
        let read = async |identity, repo| {
            let request = call("status.overview", json!({"identity": identity, "progress_repo": repo}));
            let reply = rpc_response(&post(addr, "/rpc", &headers, &request).await);
            assert!(reply.get("result").is_some());
            assert!(!reply.to_string().contains("private fixture"));
            reply["result"]["progress"]["batch_verification"].clone()
        };
        let compare_native = async |progress: &Value, expected_state: CurrentBatchCheckState| {
            let native = crate::api::dispatch(
                &state,
                method::StatusBatchCheckCurrent::NAME,
                json!({"identity": "a", "repo": "alpha"}),
            )
            .await
            .unwrap();
            assert_eq!(native["state"], json!(expected_state));
            for field in ["current_commit", "check", "last_attempt", "last_successful_commit"] {
                assert_eq!(native[field], progress[field], "{field}");
            }
        };

        let expected_failure = json!({"commit": failed, "state": {"type": "failed"},
            "queued_ms": VERIFICATION_TIME + 10_000, "started_ms": VERIFICATION_TIME + 11_000,
            "ended_ms": VERIFICATION_TIME + 14_000, "diagnostic": "Full check exited with code 3"});
        let status = read("a", "alpha").await;
        assert_eq!(status, json!({"enabled": true, "current_commit": failed,
            "check": expected_failure, "last_attempt": expected_failure, "last_successful_commit": old}));
        compare_native(&status, CurrentBatchCheckState::Checked).await;

        git.run(&["branch", "--force", "checked", &unchecked], None).unwrap();
        assert_eq!(read("a", "alpha").await["current_commit"], failed);
        observe_tip().await;
        let status = read("a", "alpha").await;
        assert_eq!(status["current_commit"], unchecked);
        assert_eq!(status["check"], Value::Null);
        assert_eq!(status["last_attempt"], expected_failure);
        assert_eq!(status["last_successful_commit"], old);
        compare_native(&status, CurrentBatchCheckState::Unchecked).await;

        git.run(&["branch", "--delete", "checked"], None).unwrap();
        observe_tip().await;
        let status = read("a", "alpha").await;
        assert_eq!(status["current_commit"], Value::Null);
        assert_eq!(status["check"], Value::Null);
        assert_eq!(status["last_attempt"], expected_failure);
        compare_native(&status, CurrentBatchCheckState::UnknownTip).await;
        assert_eq!(read("b", "alpha").await, Value::Null);
        assert_eq!(read("a", "gamma").await["last_attempt"], Value::Null);
    })
    .await;
    crate::state::shut_down(Arc::try_unwrap(state).unwrap().identities).await;
}

async fn seed_verdicts(world: &World, identity: &str, name: &str, offset: i64) {
    let item = ItemId::new(format!("{name}#31"));
    let repo = &world.config().repos[name];
    let at_ms = VERIFICATION_TIME + offset;
    let mut writes = vec![Write::Item(NewItem {
        item: item.clone(),
        name: name.to_owned(),
        repo: repo.key.clone(),
        card_key: Some("31".to_owned()),
        at_ms,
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
        let stepped = step(&state, &event, &Ctx::at(at_ms)).unwrap();
        state = stepped.item.clone();
        writes.push(Write::Transition { stepped, at_ms });
    }
    for run in 1..=7 {
        writes.push(Write::VerdictStarted(VerdictStart {
            item: item.clone(),
            attempt: 1,
            run,
            command: "synthetic command".to_owned(),
            pid: 42,
            pid_started_ms: at_ms,
            started_ms: at_ms,
        }));
        if run <= 6 {
            writes.push(Write::VerdictEnded(VerdictEnd {
                item: item.clone(),
                attempt: 1,
                run,
                result: if run == 6 {
                    RunResult::Pass
                } else {
                    RunResult::Fail
                },
                exit_code: None,
                duration_ms: 1_375,
                verdict_line: None,
                tail: Some("synthetic output".to_owned()),
                ended_ms: at_ms + i64::from(run),
            }));
        }
    }
    world.state.identities[identity]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
}

#[tokio::test]
async fn progress_reads_five_completed_verdicts_even_after_landing() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    seed_verdicts(&world, "a", "alpha", 0).await;
    seed_verdicts(&world, "a", "gamma", 10).await;
    seed_verdicts(&world, "b", "beta", 20).await;

    with_server(world, async |addr, token| {
        let headers = auth(addr, token);
        for (identity, repo, offset) in [("a", "alpha", 0), ("a", "gamma", 10), ("b", "beta", 20)] {
            let request = call(
                "status.overview",
                json!({"identity": identity, "progress_repo": repo}),
            );
            let reply = rpc_response(&post(addr, "/rpc", &headers, &request).await);
            let result = &reply["result"];
            let overview = result["repos"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["repo"] == repo)
                .unwrap();
            assert_eq!(overview["state"], "idle");
            let recent = result["progress"]["recent_verifications"]
                .as_array()
                .unwrap();
            let expected: Vec<_> = (2..=6)
                .rev()
                .map(|run| {
                    json!({
                        "item": format!("{repo}#31"),
                        "attempt": 1,
                        "run": run,
                        "result": if run == 6 { "pass" } else { "fail" },
                        "ended_ms": VERIFICATION_TIME + offset + run,
                        "duration_ms": 1375,
                    })
                })
                .collect();
            assert_eq!(recent, &expected);
            assert!(!result.to_string().contains("synthetic command"));
            assert!(!result.to_string().contains("synthetic output"));
        }
    })
    .await;
}
