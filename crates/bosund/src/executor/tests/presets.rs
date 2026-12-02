//! The presets of #9: a card's preset label picks the model and effort of its sessions, a card
//! without one gets `medium`, the card's own `model` and `effort` keys win, and each attempt
//! records its preset, which the item report shows.

use super::effort::{flag_of, id, report_of, run_to_done};
use super::*;

fn medium_config(scene: &Scene, provider: &str, model: &str, effort: &str) -> String {
    format!(
        "{}\n[identity.test.preset.medium]\nprovider = '{provider}'\nmodel = '{model}'\n\
         effort = '{effort}'\n",
        scene.config_text("'docs/frozen'")
    )
}

fn start_with_config(scene: &Scene) -> (watch::Sender<Arc<Config>>, JoinHandle<()>) {
    let (tx, rx) = watch::channel(Arc::new(scene.config()));
    let (options, deps) = scene.options_and_deps(None, scene.queue());
    let task = tokio::spawn(Loop::new(options, deps, rx).run());
    (tx, task)
}

/// A reload changes the default preset and makes `high` a preset label in the same loop.
/// `mutant_loop_presets_at_start` makes the next unlabelled card keep asking for `sonnet`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preset_edit_takes_effect_at_the_next_claim() {
    let scene = Scene::new().await;
    std::fs::write(
        &scene.config_path,
        medium_config(&scene, "claude", "sonnet", "medium"),
    )
    .unwrap();
    for n in 1..=3 {
        scene.script(
            n,
            &[
                format!("argv {}", scene.path(&format!("argv{n}")).display()),
                format!("commit file{n}.txt x"),
            ],
        );
    }
    scene.write_board(&[card(1, "Before reload", "test -f file1.txt", "Item one.")]);
    let (tx, task) = start_with_config(&scene);
    let done = State::Done(Outcome::Pass);
    let limit = Duration::from_secs(60);
    assert_eq!(ended(&scene, 1, limit).await, done);
    assert_eq!(flag_of(&scene, 1, "--model").as_deref(), Some("sonnet"));
    drained(&scene).await;

    let updated = format!(
        "{}\n[identity.test.preset.high]\nprovider = 'claude'\nmodel = 'opus'\n",
        medium_config(&scene, "claude", "fable", "high")
    );
    std::fs::write(&scene.config_path, updated).unwrap();
    tx.send(Arc::new(scene.config())).unwrap();
    let mut high = card(3, "New label", "test -f file3.txt", "Item three.");
    high.labels = vec!["high".into()];
    scene.write_board(&[
        card(2, "After reload", "test -f file2.txt", "Item two."),
        high,
    ]);

    assert_eq!(ended(&scene, 2, limit).await, done);
    assert_eq!(flag_of(&scene, 2, "--model").as_deref(), Some("fable"));
    assert_eq!(flag_of(&scene, 2, "--effort").as_deref(), Some("high"));
    assert_eq!(ended(&scene, 3, limit).await, done);
    assert_eq!(flag_of(&scene, 3, "--model").as_deref(), Some("opus"));
    let attempts = scene.store.reader().attempts(&id(3)).await.unwrap();
    assert_eq!(attempts[0].preset.as_deref(), Some("high"));
    drained(&scene).await;

    // The planner now sees both preset labels and bounces the card before claiming it.
    let mut two = card(4, "Two presets", "true", "Item four.");
    two.labels = vec!["high".into(), "medium".into()];
    scene.write_board(&[two]);
    assert_eq!(ended(&scene, 4, limit).await, State::NeedsYou(Reason::Lint));
    let transitions = scene.store.reader().transitions(&id(4)).await.unwrap();
    assert_eq!(transitions.len(), 1, "{transitions:#?}");
    assert_eq!(transitions[0].from, State::Ready.as_str());
    drained(&scene).await;
    task.abort();
}

/// A running item keeps its claim's model, effort and provider across a preset edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preset_edit_leaves_the_item_in_flight_alone() {
    let mut scene = Scene::new().await;
    super::providers::with_codex(&mut scene, false);
    std::fs::write(
        &scene.config_path,
        medium_config(&scene, "claude", "sonnet", "medium"),
    )
    .unwrap();
    scene.write_board(&[card(1, "In flight", "test -f file1.txt", "Item one.")]);
    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit file1.txt x".to_owned(),
        ],
    );
    let (tx, task) = start_with_config(&scene);
    wait_file(&started).await;

    std::fs::write(
        &scene.config_path,
        medium_config(&scene, "codex", "gpt", "high"),
    )
    .unwrap();
    tx.send(Arc::new(scene.config())).unwrap();
    std::fs::write(&go, "").unwrap();
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(60)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();

    let attempts = scene.store.reader().attempts(&id(1)).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].snapshot_provider.as_deref(), Some("claude"));
    assert_eq!(attempts[0].effort.as_deref(), Some("medium"));
    let report = report_of(&scene, 1);
    assert!(report.contains("- Model asked: `sonnet`"), "{report}");
}

/// A fallback already chosen under a hold stays in the snapshot. The next claim under
/// the same hold sees the new order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repo_model_priority_reloads_for_new_claims_and_keeps_the_snapshot_in_flight() {
    let mut scene = Scene::with_worktrees(None).await;
    super::providers::with_codex(&mut scene, true);
    let config = |scene: &Scene| {
        format!(
            "{}\n[identity.test.preset.quick]\nprovider = 'claude'\nmodel = 'sonnet'\n\
             [identity.test.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n",
            medium_config(scene, "codex", "gpt", "medium")
        )
    };
    scene.repo_more = "preset = 'medium'\nfallback = ['quick', 'deep']\n".to_owned();
    std::fs::write(&scene.config_path, config(&scene)).unwrap();
    scene
        .control
        .set_limit("test", "codex", scene.clock.wall_ms() + 3_600_000);

    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit file1.txt x".to_owned(),
        ],
    );
    scene.script(2, &["commit file2.txt x".to_owned()]);
    scene.write_board(&[card(1, "In flight", "test -f file1.txt", "Item one.")]);
    let (tx, task) = start_with_config(&scene);
    wait_file(&started).await;

    scene.repo_more = "preset = 'medium'\nfallback = ['deep', 'quick']\n".to_owned();
    std::fs::write(&scene.config_path, config(&scene)).unwrap();
    tx.send(Arc::new(scene.config())).unwrap();
    std::fs::write(&go, "").unwrap();
    let done = State::Done(Outcome::Pass);
    let limit = Duration::from_secs(60);
    assert_eq!(ended(&scene, 1, limit).await, done);
    drained(&scene).await;

    let mut cards = scene.cards();
    cards.push(card(2, "After reload", "test -f file2.txt", "Item two."));
    scene.write_board(&cards);
    assert_eq!(ended(&scene, 2, limit).await, done);
    drained(&scene).await;
    task.abort();

    let reader = scene.store.reader();
    for (n, preset, model) in [(1, "quick", "sonnet"), (2, "deep", "opus")] {
        let snapshot = reader.snapshot(&id(n)).await.unwrap().unwrap();
        let settings: serde_json::Value = serde_json::from_str(&snapshot.contract_json).unwrap();
        assert_eq!(settings["preset"], preset);
        assert_eq!(settings["session_model"], model);
        assert_eq!(settings["preset_first"], "medium");
    }
}

/// The identity `test` has `medium` (`sonnet`, `medium`) and `high` (`fable`, `xhigh`). Card 1
/// has no label and gets `medium`; card 2 is labelled `high` and gets it; card 3 is labelled
/// `high` and names `model = "haiku"`, which wins over the preset's model while the preset's
/// effort stays. `mutant_loop_preset_card_key_ignored` gives card 3 `fable`;
/// `mutant_store_attempt_preset_dropped` leaves the attempts' preset empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_labelled_card_runs_with_its_preset_and_a_card_key_wins() {
    let scene = Scene::new().await;
    let text = format!(
        "{}\n[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\
         effort = 'medium'\n\n[identity.test.preset.high]\nprovider = 'claude'\n\
         model = 'fable'\neffort = 'xhigh'\n",
        scene.config_text("'docs/frozen'")
    );
    std::fs::write(&scene.config_path, text).unwrap();
    let mut high = card(2, "Labelled", "test -f file2.txt", "Item two.");
    high.labels = vec!["high".into()];
    let mut haiku = card(3, "Labelled and keyed", "test -f file3.txt", "Item three.");
    haiku.labels = vec!["high".into()];
    haiku.body = haiku
        .body
        .replace("verdict = ", "model = \"haiku\"\nverdict = ");
    scene.write_board(&[
        card(1, "Unlabelled", "test -f file1.txt", "Item one."),
        high,
        haiku,
    ]);
    run_to_done(&scene, &[1, 2, 3]).await;

    for (n, preset, model, effort) in [
        (1, "medium", "sonnet", "medium"),
        (2, "high", "fable", "xhigh"),
        (3, "high", "haiku", "xhigh"),
    ] {
        assert_eq!(
            flag_of(&scene, n, "--model").as_deref(),
            Some(model),
            "item {n}"
        );
        assert_eq!(
            flag_of(&scene, n, "--effort").as_deref(),
            Some(effort),
            "item {n}"
        );
        let attempts = scene.store.reader().attempts(&id(n)).await.unwrap();
        let first = attempts.iter().find(|a| a.attempt.number == 1).unwrap();
        assert_eq!(first.preset.as_deref(), Some(preset), "item {n}'s attempt");
        assert_eq!(first.effort.as_deref(), Some(effort), "item {n}'s attempt");
    }
    let report = report_of(&scene, 2);
    assert!(report.contains("; preset `high`"), "{report}");
    assert!(report.contains("- Model asked: `fable`"), "{report}");
    let report = report_of(&scene, 3);
    assert!(report.contains("- Model asked: `haiku`"), "{report}");
}

/// #284: card 1 is labelled `medium` and `high`, a lint error (#276), and is bounced: Needs
/// you, lint. In the same loop (the lint cache is the loop's), its labels are edited to `high`
/// alone, its body unchanged, and it is moved back to Ready: it is linted again, claimed, and
/// ends Done with preset `high`. `mutant_loop_lint_cache_ignores_labels` compares the cached
/// lint's body only, so the card is bounced again and never claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_label_edit_is_linted_again() {
    let scene = Scene::new().await;
    let text = format!(
        "{}\n[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\
         effort = 'medium'\n\n[identity.test.preset.high]\nprovider = 'claude'\n\
         model = 'fable'\neffort = 'xhigh'\n",
        scene.config_text("'docs/frozen'")
    );
    std::fs::write(&scene.config_path, text).unwrap();
    let mut two = card(1, "Two presets", "test -f file1.txt", "Item one.");
    two.labels = vec!["medium".into(), "high".into()];
    scene.write_board(&[two]);
    scene.script(1, &["commit file1.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(60)).await,
        State::NeedsYou(Reason::Lint)
    );
    // The bounce's column write lands first, else it would move the edited card back.
    drained(&scene).await;
    let before = scene.store.reader().transitions(&id(1)).await.unwrap();
    let seq = before.last().unwrap().seq;

    let mut one = card(1, "Two presets", "test -f file1.txt", "Item one.");
    one.labels = vec!["high".into()];
    scene.write_board(&[one]);
    // Item 1 is terminal already (its bounce): it ends again past its stored transitions.
    let mut state = None;
    wait_for(
        "item 1 to end again",
        Duration::from_secs(120),
        async || {
            let item = scene.item(1).await;
            state = item.as_ref().map(|i| i.state);
            item.is_some_and(|i| i.seq > seq) && terminal(state)
        },
    )
    .await;
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, Some(State::Done(Outcome::Pass)));
    let attempts = scene.store.reader().attempts(&id(1)).await.unwrap();
    let last = attempts.iter().max_by_key(|a| a.attempt.number).unwrap();
    assert_eq!(last.preset.as_deref(), Some("high"), "{attempts:#?}");
}
