//! A selected web overview projects one scheduler candidate or an observed model.

use bosun_core::{Ctx, Event, Item, ItemId, SpawnMode, step};
use bosun_store::{NewItem, RunStart, Write};

use super::*;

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
        for (params, progress) in [
            (json!({"identity": "a"}), None),
            (json!({"identity": "a", "progress_repo": "beta"}), None),
            (json!({"identity": "b", "progress_repo": "alpha"}), None),
            (
                json!({"identity": "a", "progress_repo": "alpha"}),
                Some(json!({"repo": "alpha", "model": "observed-model", "next_ready": null})),
            ),
            (
                json!({"identity": "a", "progress_repo": "gamma"}),
                Some(json!({"repo": "gamma", "model": null, "next_ready": 19})),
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
            json!({"repo": "gamma", "model": null, "next_ready": null})
        );
    })
    .await;
}
