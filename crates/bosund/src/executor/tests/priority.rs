//! The strict repository priority in the loop (#9, #10): the loops of one identity's
//! repositories claim through its session slots ([`crate::slots`]). Under the default limit of
//! one, the highest priority with a claimable card runs first and a lower loop waits for the
//! slot; a higher loop that wants the slot takes it before the lower one's next card; an item in
//! flight at a restart keeps its slot; `sessions = 2` lets two repositories run at once.
//!
//! Two scenes of identity `test` share one `Control` (each keeps its own store and board);
//! order is read from the marker files the sessions write and their modification times.

use crate::slots::SlotState;

use super::*;

/// How long one scene may take.
const LIMIT: Duration = Duration::from_secs(240);

/// Rewrites the scene's configuration after its fields changed.
fn configure(scene: &Scene) {
    std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
}

/// The modification time of `path`.
fn mtime(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

/// Two scenes of identity `test` sharing one `Control`: `hi` (`priority = 10`) and `lo` (the
/// default 0), with `identity_more` in both identities.
async fn pair(identity_more: &str) -> (Scene, Scene) {
    let mut hi = Scene::new().await;
    let mut lo = Scene::new().await;
    hi.name = "hi".to_owned();
    lo.name = "lo".to_owned();
    hi.repo_more = "priority = 10\n".to_owned();
    for scene in [&mut hi, &mut lo] {
        scene.identity_more = identity_more.to_owned();
        configure(scene);
    }
    lo.control = hi.control.clone();
    (hi, lo)
}

/// The seat state of repository `repo` in identity `test`'s slots.
fn seat(scene: &Scene, repo: &str) -> Option<SlotState> {
    scene
        .control
        .slots_of("test")
        .and_then(|view| view.repos.get(repo).copied())
}

/// A script that writes `start<card>`, waits for `release` if `wait`, and commits `file`.
fn marked(scene: &Scene, card: u64, wait: Option<&str>, file: &str) {
    let mut lines = vec![format!(
        "write {} x",
        scene.path(&format!("start{card}")).display()
    )];
    if let Some(release) = wait {
        lines.push(format!("wait {}", scene.path(release).display()));
    }
    lines.push(format!("commit {file} {file}"));
    scene.script(card, &lines);
}

/// Aborts the scenes' loops and watchers and awaits them.
async fn stop(tasks: Vec<(JoinHandle<()>, JoinHandle<()>)>) {
    for (task, watcher) in tasks {
        task.abort();
        watcher.abort();
        let _ = task.await;
        let _ = watcher.await;
    }
}

/// Checks `check` every 20 ms for `span`; panics, naming `what`, the first time it fails.
async fn holds_for(what: &str, span: Duration, mut check: impl AsyncFnMut() -> Result<(), String>) {
    let until = Instant::now() + span;
    while Instant::now() < until {
        if let Err(e) = check().await {
            panic!("{what}: {e}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `hi` has cards 1 and 2, `lo` card 1. While `hi#1` runs, `lo` runs nothing and wants the one
/// slot; then `hi#2` runs before `lo#1`. `mutant_loop_slot_ungated` lets `lo#1` run beside
/// `hi#1`; `mutant_loop_slot_kept` never gives `hi`'s slot back, so `lo#1` never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_higher_priority_repository_runs_its_ready_cards_before_a_lower_one() {
    let (hi, lo) = pair("").await;
    let deadline = SceneDeadline::new(LIMIT);
    hi.write_board(&[
        card(1, "First", "test -f one.txt", "Item one."),
        card(2, "Second", "test -f two.txt", "Item two."),
    ]);
    lo.write_board(&[card(1, "Lower", "test -f one.txt", "Item one.")]);
    marked(&hi, 1, Some("release"), "one.txt");
    marked(&hi, 2, None, "two.txt");
    marked(&lo, 1, None, "one.txt");
    let tasks = vec![hi.start(None), lo.start(None)];

    wait_file_by(&hi.path("start1"), &deadline).await;
    holds_for("while hi#1 runs", Duration::from_secs(1), async || {
        if !lo.runs(1).await.is_empty() {
            return Err("lo#1 runs".to_owned());
        }
        let view = hi.control.slots_of("test").ok_or("no slots")?;
        let states = (view.held, view.limit, seat(&hi, "hi"), seat(&hi, "lo"));
        if states != (1, 1, Some(SlotState::Held), Some(SlotState::Wanting)) {
            return Err(format!("the slots: {view:?}"));
        }
        Ok(())
    })
    .await;

    std::fs::write(hi.path("release"), "x").unwrap();
    for (scene, n) in [(&hi, 1), (&hi, 2), (&lo, 1)] {
        let state = ended_by(scene, n, &deadline).await;
        assert!(
            matches!(state, State::Done(_)),
            "{}#{n}: {state:?}",
            scene.name
        );
    }
    let (hi1, hi2, lo1) = (
        mtime(&hi.path("start1")),
        mtime(&hi.path("start2")),
        mtime(&lo.path("start1")),
    );
    assert!(hi2 > hi1, "hi#2 started before hi#1: {hi2:?} {hi1:?}");
    assert!(lo1 > hi2, "lo#1 started before hi#2: {lo1:?} {hi2:?}");
    stop(tasks).await;
}

/// `lo` has cards 1 and 2 and runs its first; `hi`'s board gets card 1 meanwhile, and `hi`
/// wants the slot all the while `lo#1` runs. Once `lo#1` ends, `hi#1` starts before `lo#2`.
/// `mutant_loop_want_forgotten` leaves `hi` idle between its polls, and `lo#2` takes the slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_higher_repository_waiting_for_the_slot_takes_it_before_the_lower_ones_next_card() {
    let (hi, lo) = pair("").await;
    let deadline = SceneDeadline::new(LIMIT);
    hi.write_board(&[]);
    lo.write_board(&[
        card(1, "First", "test -f one.txt", "Item one."),
        card(2, "Second", "test -f two.txt", "Item two."),
    ]);
    marked(&lo, 1, Some("release"), "one.txt");
    marked(&lo, 2, None, "two.txt");
    marked(&hi, 1, None, "one.txt");
    let tasks = vec![hi.start(None), lo.start(None)];

    wait_file_by(&lo.path("start1"), &deadline).await;
    hi.write_board(&[card(1, "Higher", "test -f one.txt", "Item one.")]);
    wait_by("hi to want the slot", &deadline, async || {
        seat(&hi, "hi") == Some(SlotState::Wanting)
    })
    .await;
    holds_for("while lo#1 runs", Duration::from_secs(1), async || {
        let state = seat(&hi, "hi");
        if state != Some(SlotState::Wanting) {
            return Err(format!("hi is {state:?}"));
        }
        if !hi.runs(1).await.is_empty() {
            return Err("hi#1 runs".to_owned());
        }
        Ok(())
    })
    .await;

    std::fs::write(lo.path("release"), "x").unwrap();
    for (scene, n) in [(&lo, 1), (&hi, 1), (&lo, 2)] {
        let state = ended_by(scene, n, &deadline).await;
        assert!(
            matches!(state, State::Done(_)),
            "{}#{n}: {state:?}",
            scene.name
        );
    }
    let (hi1, lo2) = (mtime(&hi.path("start1")), mtime(&lo.path("start2")));
    assert!(hi1 < lo2, "lo#2 started before hi#1: {lo2:?} {hi1:?}");
    stop(tasks).await;
}

/// `hi#1` parks on a limit without a reset (the default backoff; it holds no identity, #269),
/// the daemon is restarted over the same store, and `lo` starts with card 1: the recovered
/// item keeps its slot, so `lo` waits until `hi#1` resumes and ends.
/// `mutant_loop_slot_not_reseated` leaves the recovered seat idle, and `lo#1` runs at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_item_in_flight_at_a_restart_keeps_its_slot() {
    let (hi, lo) = pair("").await;
    let deadline = SceneDeadline::new(LIMIT);
    let m = |name: &str| hi.path(name).display().to_string();
    hi.write_board(&[card(1, "Limited", "test -f one.txt", "Item one.")]);
    hi.script(
        1,
        &[
            format!(
                "once {} replay {}",
                m("m1"),
                Scene::stream("limit-no-reset.jsonl")
            ),
            format!("once {} exit 1", m("m2")),
            "commit one.txt one".to_owned(),
        ],
    );
    lo.write_board(&[card(1, "Lower", "test -f one.txt", "Item one.")]);
    marked(&lo, 1, None, "one.txt");

    let first = hi.start(None);
    wait_by("the limit to park hi#1", &deadline, async || {
        matches!(hi.state(1).await, Some(State::Parked(_)))
    })
    .await;
    stop(vec![first]).await;
    let mut tasks = vec![hi.start(None)];
    tasks.push(lo.start(None));

    // Both loops have ended a poll (or recovered an item) since they started.
    wait_by("both loops to be known", &deadline, async || {
        [seat(&hi, "hi"), seat(&hi, "lo")]
            .iter()
            .all(|s| s.is_some_and(|s| s != SlotState::Starting))
    })
    .await;
    holds_for("while hi#1 is parked", Duration::from_secs(1), async || {
        if !lo.runs(1).await.is_empty() {
            return Err("lo#1 runs".to_owned());
        }
        let states = (seat(&hi, "hi"), seat(&hi, "lo"));
        if states != (Some(SlotState::Held), Some(SlotState::Wanting)) {
            return Err(format!("the slots: {:?}", hi.control.slots_of("test")));
        }
        Ok(())
    })
    .await;

    hi.clock.advance(Duration::from_mins(16));
    let state = ended_by(&hi, 1, &deadline).await;
    assert_eq!(state, State::Done(Outcome::Pass));
    let item = hi.item(1).await.unwrap();
    assert_eq!((item.attempts, item.failed), (1, 0), "{item:?}");
    let state = ended_by(&lo, 1, &deadline).await;
    assert!(matches!(state, State::Done(_)), "lo#1: {state:?}");
    stop(tasks).await;
}

/// With `sessions = 2` both `hi#1` and `lo#1` run at once. `mutant_loop_limit_fixed_at_one`
/// holds the second back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_slots_let_two_repositories_of_the_identity_run_at_once() {
    let (hi, lo) = pair("sessions = 2\n").await;
    let deadline = SceneDeadline::new(LIMIT);
    for scene in [&hi, &lo] {
        scene.write_board(&[card(1, "Both", "test -f one.txt", "Item one.")]);
        marked(scene, 1, Some("release"), "one.txt");
    }
    let tasks = vec![hi.start(None), lo.start(None)];

    wait_file_by(&hi.path("start1"), &deadline).await;
    wait_file_by(&lo.path("start1"), &deadline).await;
    let view = hi.control.slots_of("test").unwrap();
    assert_eq!((view.held, view.limit), (2, 2), "{view:?}");

    for scene in [&hi, &lo] {
        std::fs::write(scene.path("release"), "x").unwrap();
    }
    for scene in [&hi, &lo] {
        let state = ended_by(scene, 1, &deadline).await;
        assert!(
            matches!(state, State::Done(_)),
            "{}#1: {state:?}",
            scene.name
        );
    }
    stop(tasks).await;
}
