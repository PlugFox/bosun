//! The quarantine of a probed device after a run (#206): once an item's lease on `rig` ends, a
//! spawned watch probes it while the loop runs the next card; a probe that does not pass within
//! `quarantine_grace` quarantines it until an operator clears it, even when the device answers
//! again, and a probe that passes within it ends the watch.

use super::leases::card_needing;
use super::probes::{channel, probes, unhealthy};
use super::*;
use crate::leases::Leases;

/// How long one item of these scenes may take.
const LIMIT: Duration = Duration::from_secs(180);

/// A worktree-mode scene with `[resource.rig]`, whose probe counts its runs in `probes` and
/// passes while `rig-up` exists (it does at the start), with a grace of 5 min, the channel `ops`
/// for `resource_unhealthy`, and its own lease manager. The scene's wall clock runs with the
/// real one, so the grace is long enough for the next card to run within it on a slow machine.
async fn rig_scene() -> (Scene, Arc<Leases>) {
    let mut scene = Scene::with_worktrees(None).await;
    scene.config_more = format!(
        "[resource.rig]\nkind = \"device\"\nprobe = '''echo probe >> \"{}\"; test -f \"{}\"'''\n\
         quarantine_grace = \"5m\"\n",
        sh_path(&scene.path("probes")),
        sh_path(&scene.path("rig-up")),
    );
    std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
    std::fs::write(scene.path("rig-up"), "").unwrap();
    channel(&scene).await;
    let leases = Arc::new(
        Leases::new(
            &scene.config(),
            &crate::leases::journal_path(&scene.path("state").join("bosun.token")),
        )
        .unwrap(),
    );
    scene.leases = Some(leases.clone());
    (scene, leases)
}

/// Card 1's verdict: it passes and takes the device off the bus.
fn takes_the_rig_away(scene: &Scene) -> String {
    format!(
        "test -f one.txt && rm -f \"{}\"",
        sh_path(&scene.path("rig-up"))
    )
}

/// The instances the quarantine file lists.
fn quarantined(leases: &Leases) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(leases.quarantine_file()) else {
        return Vec::new();
    };
    let file: serde_json::Value = serde_json::from_str(&text).unwrap();
    file["quarantines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["instance"].as_str().unwrap().to_owned())
        .collect()
}

/// The queued `resource_unhealthy` notices of a quarantine of `rig`.
async fn quarantine_notices(scene: &Scene) -> Vec<bosun_store::NoticeRow> {
    unhealthy(scene)
        .await
        .into_iter()
        .filter(|r| r.key.starts_with("resource_quarantined:rig/"))
        .collect()
}

/// The detail of the probe wait of `demo#<card>`, if it waits on `rig`.
fn waits_on_rig(scene: &Scene, card: u64) -> Option<String> {
    scene
        .blockers
        .probing_of("demo")
        .into_iter()
        .find(|w| w.item == ItemId::new(format!("demo#{card}")) && w.resource == "rig")
        .map(|w| w.streak.detail)
}

/// Card 1 needs `rig` and its verdict removes `rig-up` (the run takes the device off the bus);
/// card 2 needs nothing; card 3 needs `rig`. Card 1 ends Done, and with the clock standing
/// still card 2 ends Done while the watch keeps failing; card 3 waits in Ready on the watched
/// `rig`. Past the 5 min grace `rig` is quarantined, with one notice on the store. The device
/// reconnects and two minutes pass: card 3 still waits, `rig` is not probed, and its wait reads
/// `quarantined: exit 1`. Cleared, card 3 is claimed and ends Done.
/// `mutant_leases_quarantine_cleared_on_reconnect` probes the quarantined `rig` and clears it,
/// so card 3 runs; `mutant_leases_watch_inline` awaits the watch, so card 2 never ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_gone_after_a_run_is_quarantined_and_stays_so_when_it_answers_again() {
    let (scene, leases) = rig_scene().await;
    scene.write_board(&[
        card_needing(1, &takes_the_rig_away(&scene), &["rig"]),
        card_needing(2, "test -f two.txt", &[]),
        card_needing(3, "test -f three.txt", &["rig"]),
    ]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    scene.script(3, &["commit three.txt three".to_owned()]);
    let (task, watcher) = scene.start(None);

    let one = ended(&scene, 1, LIMIT).await;
    assert!(matches!(one, State::Done(_)), "{one:?}");
    let two = ended(&scene, 2, Duration::from_secs(60)).await;
    assert!(matches!(two, State::Done(_)), "{two:?}");
    wait_for("card 3 to wait on the watched rig", LIMIT, async || {
        waits_on_rig(&scene, 3).is_some_and(|d| d.starts_with("watched"))
    })
    .await;
    let three = scene.item(3).await.expect("card 3 has its row");
    assert_eq!(three.state, State::Ready, "{three:?}");
    assert_eq!(three.attempts, 0, "{three:?}");
    assert_eq!(scene.runs(3).await.len(), 0);
    assert_eq!(quarantined(&leases), Vec::<String>::new());

    // Past the grace: the watch's next failing probe quarantines `rig`.
    scene.clock.advance(Duration::from_mins(6));
    wait_for("the quarantine of rig", LIMIT, async || {
        quarantined(&leases) == ["rig"]
    })
    .await;
    wait_for("the quarantine's notice", LIMIT, async || {
        !quarantine_notices(&scene).await.is_empty()
    })
    .await;
    let rows = quarantine_notices(&scene).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].item.as_deref(), Some("demo#1"));
    assert_eq!(rows[0].facts["resource"], "rig");
    assert_eq!(rows[0].facts["quarantine"], "set");
    assert_eq!(rows[0].facts["failure"], "exit 1");
    assert_eq!(rows[0].facts["grace_s"], "300");
    wait_for("card 3 to wait on the quarantined rig", LIMIT, async || {
        waits_on_rig(&scene, 3).is_some_and(|d| d.starts_with("quarantined"))
    })
    .await;

    // The device reconnects and two minutes pass: it stays quarantined, unprobed.
    let before = probes(&scene);
    std::fs::write(scene.path("rig-up"), "").unwrap();
    scene.clock.advance(Duration::from_mins(2));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let three = scene.item(3).await.expect("card 3 has its row");
    assert_eq!(three.state, State::Ready, "{three:?}");
    assert_eq!(scene.runs(3).await.len(), 0);
    assert_eq!(probes(&scene), before, "the quarantined rig was probed");
    let detail = waits_on_rig(&scene, 3).expect("card 3 waits on rig");
    assert!(detail.starts_with("quarantined: exit 1"), "{detail:?}");
    assert_eq!(quarantine_notices(&scene).await.len(), 1);

    // An operator clears it: card 3 is claimed and ends Done.
    assert!(leases.clear_quarantine("rig"));
    let three = ended(&scene, 3, LIMIT).await;
    assert!(matches!(three, State::Done(_)), "{three:?}");

    task.abort();
    watcher.abort();
    let _ = task.await;
    let _ = watcher.await;
}

/// #11 B: card 1 needs `rig`, which is hot before the start; card 2 needs nothing. Card 2 ends
/// Done while card 1 stays in Ready with no attempt and no claim comment, waiting on `rig` with
/// the heat's detail, and nothing is told (a device cools by itself). Once `rig` cools, card 1
/// is claimed and ends Done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hot_device_keeps_its_card_ready_until_it_cools() {
    let (scene, leases) = rig_scene().await;
    scene.write_board(&[
        card_needing(1, "test -f one.txt", &["rig"]),
        card_needing(2, "test -f two.txt", &[]),
    ]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    let detail = "hot: battery 42.1 C at or above 42.0 C";
    let hot = crate::leases::Hot {
        detail: detail.to_owned(),
        since_ms: scene.clock.wall_ms(),
    };
    assert!(leases.set_hot("rig", Some(hot)));
    let (task, watcher) = scene.start(None);

    let two = ended(&scene, 2, LIMIT).await;
    assert!(matches!(two, State::Done(_)), "{two:?}");
    wait_for("card 1 to wait on the hot rig", LIMIT, async || {
        waits_on_rig(&scene, 1).is_some()
    })
    .await;
    assert_eq!(waits_on_rig(&scene, 1).as_deref(), Some(detail));
    let one = scene.item(1).await.expect("card 1 has its row");
    assert_eq!(one.state, State::Ready, "{one:?}");
    assert_eq!(one.attempts, 0, "{one:?}");
    assert_eq!(scene.runs(1).await.len(), 0);
    let on_board = scene.cards();
    let card_one = on_board.iter().find(|c| c.id.0 == 1).unwrap();
    assert_eq!(card_one.column, Column::Ready);
    assert!(
        !card_one
            .comments
            .iter()
            .any(|c| c.key.as_deref().is_some_and(|k| k.starts_with("claim:"))),
        "{card_one:?}"
    );
    assert_eq!(unhealthy(&scene).await.len(), 0, "a hot device was told");

    assert!(leases.set_hot("rig", None));
    let one = ended(&scene, 1, LIMIT).await;
    assert!(matches!(one, State::Done(_)), "{one:?}");
    assert_eq!(unhealthy(&scene).await.len(), 0);

    task.abort();
    watcher.abort();
    let _ = task.await;
    let _ = watcher.await;
}

/// Card 1 takes the device off the bus as above; card 2 needs `rig`. Once the watch probed and
/// failed, the device reconnects within the grace (the clock stands still): the watch ends,
/// card 2 is claimed and ends Done, and nothing is quarantined or told.
/// `mutant_leases_quarantine_without_grace` quarantines at the first failing probe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_back_within_its_grace_is_not_quarantined() {
    let (scene, leases) = rig_scene().await;
    scene.write_board(&[
        card_needing(1, &takes_the_rig_away(&scene), &["rig"]),
        card_needing(2, "test -f two.txt", &["rig"]),
    ]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    let (task, watcher) = scene.start(None);

    let one = ended(&scene, 1, LIMIT).await;
    assert!(matches!(one, State::Done(_)), "{one:?}");
    // The claim's probe ran once; the watch's first probe is the second run. Its failure is
    // seen when the next one starts (or, failing the test, when it quarantined).
    wait_for("the watch's first probe", LIMIT, async || {
        probes(&scene) >= 2
    })
    .await;
    wait_for("the watch's first probe to fail", LIMIT, async || {
        probes(&scene) >= 3 || !quarantined(&leases).is_empty()
    })
    .await;
    assert_eq!(quarantined(&leases), Vec::<String>::new());
    std::fs::write(scene.path("rig-up"), "").unwrap();

    let two = ended(&scene, 2, LIMIT).await;
    assert!(matches!(two, State::Done(_)), "{two:?}");
    assert_eq!(quarantined(&leases), Vec::<String>::new());
    assert_eq!(quarantine_notices(&scene).await.len(), 0);

    task.abort();
    watcher.abort();
    let _ = task.await;
    let _ = watcher.await;
}

/// Card 1 needs `rig`; once its session runs the device goes off the bus and `[repo.demo]`
/// leaves the configuration (renamed `alpha`; `[resource.rig]` stays). Card 1 ends Needs you
/// (`config_changed`) and its lease's release still watches `rig`, probed as the repository was
/// last seen: past the grace it is quarantined, with one notice of `demo#1`.
/// `mutant_loop_removed_repo_release_unwatched` releases `rig` without a watch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_released_after_its_repository_left_the_configuration_is_still_watched() {
    let (mut scene, leases) = rig_scene().await;
    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.write_board(&[card_needing(1, "test -f one.txt", &["rig"])]);
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
        ],
    );
    let (task, watcher) = scene.start(None);

    wait_for("card 1's session to start", LIMIT, async || {
        started.exists() || terminal(scene.state(1).await)
    })
    .await;
    assert!(started.exists(), "{:?}", scene.state(1).await);

    // The device is gone, and so is `[repo.demo]`.
    std::fs::remove_file(scene.path("rig-up")).unwrap();
    scene.name = "alpha".to_owned();
    let without = scene.config_text("'docs/frozen'");
    scene.name = "demo".to_owned();
    std::fs::write(&scene.config_path, without).unwrap();

    wait_for("card 1 to end", LIMIT, async || {
        terminal(scene.state(1).await)
    })
    .await;
    assert_eq!(
        scene.state(1).await,
        Some(State::NeedsYou(Reason::ConfigChanged))
    );
    wait_for("rig to be watched", LIMIT, async || {
        leases
            .gate("rig", "test")
            .is_some_and(|g| g.kind == crate::quarantine::GateKind::Watched)
    })
    .await;

    // Past the grace: the watch's next failing probe quarantines `rig`.
    scene.clock.advance(Duration::from_mins(6));
    wait_for("the quarantine of rig", LIMIT, async || {
        quarantined(&leases) == ["rig"]
    })
    .await;
    wait_for("the quarantine's notice", LIMIT, async || {
        !quarantine_notices(&scene).await.is_empty()
    })
    .await;
    let rows = quarantine_notices(&scene).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].item.as_deref(), Some("demo#1"));

    task.abort();
    watcher.abort();
    let _ = task.await;
    let _ = watcher.await;
}
