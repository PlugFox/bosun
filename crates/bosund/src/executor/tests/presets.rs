//! The presets of #9: a card's preset label picks the model and effort of its sessions, a card
//! without one gets `medium`, the card's own `model` and `effort` keys win, and each attempt
//! records its preset, which the item report shows.

use super::effort::{flag_of, id, report_of, run_to_done};
use super::*;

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
