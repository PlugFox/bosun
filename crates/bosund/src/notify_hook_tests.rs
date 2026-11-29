//! `notify.hook` (#208): the hook calls of interactive sessions over the served state of
//! `notify_tests`: identities `a` (repository `alpha`) and `b` (`beta`), each with its own
//! store and its Claude configuration directory `<tmp>/<identity>/claude`.

use std::time::Duration;

use bosun_api::rpc::code;
use bosun_core::{Ctx, Event, Item, ItemId, SpawnMode, step};
use bosun_store::{NewItem, NoticeRow, RunStart, Write};
use serde_json::{Value, json};

use crate::notify_tests::{TOKEN, World};

/// Longer than the done threshold under `cfg(test)` (200 ms).
const LONG: Duration = Duration::from_millis(300);

const SESSION: &str = "5e55a0a1-0000-4000-8000-000000000208";

/// Adds the `fake` channel `ops` of `identity` for the two session events, whose sends all
/// fail for a retry: every notice it gets stays pending, for the test to read.
async fn channel(world: &World, identity: &str, sink: &str) {
    world
        .ok(
            "notify.channel.add",
            json!({
                "operator": TOKEN,
                "identity": identity,
                "name": "ops",
                "kind": "fake",
                "params": {"sink": format!("notify-hook-tests-{sink}-{identity}"), "fail": "1000000"},
                "events": ["session_needs_you", "session_done"],
                "min_gap_s": 0,
            }),
        )
        .await;
}

/// The transcript of `session` under `owner`'s Claude configuration directory.
fn transcript(world: &World, owner: &str, session: &str) -> String {
    world.state.identities[owner]
        .transcripts
        .join("project")
        .join(format!("{session}.jsonl"))
        .display()
        .to_string()
}

/// A directory inside repository `repo` of the world.
fn inside(world: &World, repo: &str) -> String {
    world
        .dir
        .path()
        .join(repo)
        .join("src")
        .display()
        .to_string()
}

/// The params of a hook call of `session`, of `identity`, from `cwd`, with its transcript
/// under `owner`'s directory.
fn params(
    world: &World,
    identity: &str,
    owner: &str,
    session: &str,
    cwd: &str,
    event: &str,
) -> Value {
    json!({
        "operator": TOKEN,
        "identity": identity,
        "session_id": session,
        "transcript_path": transcript(world, owner, session),
        "cwd": cwd,
        "event": event,
        "background": 0,
    })
}

async fn pending(world: &World, identity: &str) -> Vec<NoticeRow> {
    world.state.identities[identity]
        .store
        .reader()
        .pending_notices("ops")
        .await
        .unwrap()
}

/// #208: a prompt longer than the threshold that stops with nothing in the background queues
/// one `session_done` on its identity's channel, named by its repository, and none on
/// another's; a second stop of the same prompt queues nothing more. Without the operator
/// token the call is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_interactive_prompt_queues_one_done_on_its_identitys_channel() {
    let world = World::new().await;
    channel(&world, "a", "long").await;
    channel(&world, "b", "long").await;
    let cwd = inside(&world, "alpha");

    let mut without = params(&world, "a", "a", SESSION, &cwd, "prompt");
    without.as_object_mut().unwrap().remove("operator");
    assert_eq!(
        world.refused("notify.hook", without).await,
        i64::from(code::UNAUTHORIZED)
    );

    world
        .ok(
            "notify.hook",
            params(&world, "a", "a", SESSION, &cwd, "prompt"),
        )
        .await;
    tokio::time::sleep(LONG).await;
    let stopped = params(&world, "a", "a", SESSION, &cwd, "stopped");
    assert_eq!(world.ok("notify.hook", stopped.clone()).await, json!({}));

    let rows = pending(&world, "a").await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].event, "session_done");
    assert_eq!(rows[0].repo, "alpha");
    assert_eq!(rows[0].item, None);
    assert_eq!(rows[0].facts["session"], &SESSION[..8]);
    assert!(
        rows[0].facts["elapsed_s"].parse::<u64>().is_ok(),
        "{rows:#?}"
    );
    assert!(rows[0].key.starts_with("session_done:"), "{rows:#?}");
    assert_eq!(pending(&world, "b").await, []);

    world.ok("notify.hook", stopped).await;
    assert_eq!(pending(&world, "a").await.len(), 1);
    world.close().await;
}

/// #2: identity `a` named with a transcript under `b`'s Claude configuration directory is
/// refused, and nothing is queued in either (`mutant_hook_any_transcript`: `a` gets it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_call_with_another_identitys_transcript_is_refused() {
    let world = World::new().await;
    channel(&world, "a", "transcript").await;
    channel(&world, "b", "transcript").await;
    let cwd = inside(&world, "alpha");
    let mut waiting = params(&world, "a", "b", SESSION, &cwd, "waiting");
    waiting["kind"] = json!("permission_prompt");
    let error = world.call("notify.hook", waiting).await.unwrap_err();
    assert_eq!(error["code"], code::INVALID_PARAMS, "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not under identity a's Claude configuration directory"),
        "{error}"
    );
    assert_eq!(pending(&world, "a").await, []);
    assert_eq!(pending(&world, "b").await, []);
    world.close().await;
}

/// #2: a session of identity `a`'s Claude configuration directory working outside every
/// repository of `a` (another identity's, sharing the directory) is answered and queues
/// nothing (`mutant_hook_any_cwd`: it notifies `a`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_call_from_outside_the_identitys_repositories_queues_nothing() {
    let world = World::new().await;
    channel(&world, "a", "outside").await;
    channel(&world, "b", "outside").await;
    let elsewhere = tempfile::tempdir().unwrap();
    let cwd = elsewhere.path().display().to_string();
    let mut waiting = params(&world, "a", "a", SESSION, &cwd, "waiting");
    waiting["kind"] = json!("permission_prompt");
    assert_eq!(world.ok("notify.hook", waiting).await, json!({}));
    // `b`'s repository is no repository of `a` either.
    let mut waiting = params(
        &world,
        "a",
        "a",
        SESSION,
        &inside(&world, "beta"),
        "waiting",
    );
    waiting["kind"] = json!("question");
    assert_eq!(world.ok("notify.hook", waiting).await, json!({}));
    assert_eq!(pending(&world, "a").await, []);
    assert_eq!(pending(&world, "b").await, []);
    world.close().await;
}

/// #208: a run's own session, should its hooks run, queues nothing
/// (`mutant_hook_run_session_notifies`: its long prompt is a done).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_sessions_hook_call_queues_nothing() {
    let world = World::new().await;
    channel(&world, "a", "run").await;
    let served = &world.state.identities["a"];
    let (name, repo) = &served.repos.snapshot().list[0].clone();
    let item = ItemId::new(format!("{name}#1"));
    let start = crate::executor::now_ms();
    let ctx = Ctx::at(start);
    let claimed = step(&Item::new(item.clone()), &Event::Claim, &ctx).unwrap();
    let running = step(&claimed.item, &Event::ClaimConfirmed, &ctx).unwrap();
    served
        .store
        .writer()
        .write(vec![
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
                at_ms: start,
            },
            Write::Run(RunStart {
                item,
                attempt: 1,
                spawn: 1,
                mode: SpawnMode::Fresh,
                provider: "claude".to_owned(),
                session_key: SESSION.to_owned(),
                started_ms: start,
                start_sha: None,
                effort: None,
                preset: None,
            }),
        ])
        .await
        .unwrap();

    let cwd = inside(&world, "alpha");
    assert_eq!(
        world
            .ok(
                "notify.hook",
                params(&world, "a", "a", SESSION, &cwd, "prompt")
            )
            .await,
        json!({})
    );
    tokio::time::sleep(LONG).await;
    assert_eq!(
        world
            .ok(
                "notify.hook",
                params(&world, "a", "a", SESSION, &cwd, "stopped")
            )
            .await,
        json!({})
    );
    assert_eq!(pending(&world, "a").await, []);
    world.close().await;
}

/// The `system_message` of a `started` of `session` of `identity` from `source`, in `repo`.
async fn started(world: &World, identity: &str, repo: &str, source: &str) -> Option<String> {
    let mut start = params(
        world,
        identity,
        identity,
        SESSION,
        &inside(world, repo),
        "started",
    );
    start["source"] = json!(source);
    let answer = world.ok("notify.hook", start).await;
    answer
        .get("system_message")
        .map(|m| m.as_str().unwrap().to_owned())
}

/// #208: an item of `a` in Needs you (lint) is named at the first session start of `a`, and
/// not at the next one; a compaction names nothing (`mutant_hook_raises_twice`: the second
/// start names it again). Nothing is queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unread_needs_you_item_is_raised_once_at_the_next_session_start() {
    let world = World::new().await;
    channel(&world, "a", "started").await;
    assert_eq!(started(&world, "a", "alpha", "startup").await, None);
    crate::notify_outbox_tests::needs_you(&world, "a", "alpha").await;

    assert_eq!(started(&world, "a", "alpha", "compact").await, None);
    let message = started(&world, "a", "alpha", "startup").await;
    assert_eq!(
        message.as_deref(),
        Some("bosun a: 1 item(s) need you: alpha#1 (lint)")
    );
    assert_eq!(started(&world, "a", "alpha", "startup").await, None);
    assert_eq!(started(&world, "a", "alpha", "resume").await, None);
    assert_eq!(started(&world, "a", "alpha", "compact").await, None);
    assert_eq!(pending(&world, "a").await, []);
    world.close().await;
}

/// #2: with items in Needs you in both `a` and `b`, `a`'s session start names only `a`'s
/// (`mutant_hook_raises_every_identity`: `beta#1` too).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_start_raises_only_its_identitys_items() {
    let world = World::new().await;
    crate::notify_outbox_tests::needs_you(&world, "a", "alpha").await;
    crate::notify_outbox_tests::needs_you(&world, "b", "beta").await;
    let message = started(&world, "a", "alpha", "resume").await.unwrap();
    assert!(message.contains("alpha#1 (lint)"), "{message}");
    assert!(!message.contains("beta"), "{message}");
    let message = started(&world, "b", "beta", "startup").await.unwrap();
    assert!(message.contains("beta#1 (lint)"), "{message}");
    assert!(!message.contains("alpha"), "{message}");
    world.close().await;
}
