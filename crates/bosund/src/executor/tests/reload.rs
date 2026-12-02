//! The reload of #10 against the registry ([`crate::loops::Loops::run`]) and a real
//! [`crate::state::State`]: a repository added to the configuration under an identity the
//! daemon serves is served, and its loop runs, without a daemon restart; a removed one's loop
//! stops and it is no longer served, until it is configured again.

use std::sync::Mutex;

use super::*;
use crate::loops::{Loops, Make};

/// How long the scene may take.
const LIMIT: Duration = Duration::from_secs(180);

/// The scene's loop parts, handed out once, on the board the registry gives.
struct Once(Mutex<Option<(Options, Deps)>>);

impl Make for Once {
    fn parts(
        &self,
        _name: &str,
        _served: &crate::state::Served,
        board: &board::Board,
    ) -> (Options, Deps) {
        let (options, mut deps) = self
            .0
            .lock()
            .unwrap()
            .take()
            .expect("the registry builds one loop only");
        deps.queue = board.queue.clone();
        (options, deps)
    }
}

/// The scene's loop parts, one set per call, in order, on the board the registry gives.
struct Sets(Mutex<std::collections::VecDeque<(Options, Deps)>>);

impl Make for Sets {
    fn parts(
        &self,
        _name: &str,
        _served: &crate::state::Served,
        board: &board::Board,
    ) -> (Options, Deps) {
        let (options, mut deps) = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("the registry builds no more loops than the scene has parts for");
        deps.queue = board.queue.clone();
        (options, deps)
    }
}

/// The configuration text `full` cut before its first `[repo.` line: its identities alone.
fn without_repos(full: &str) -> &str {
    let at = full
        .lines()
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len() + 1;
            Some((start, line))
        })
        .find(|(_, line)| line.starts_with("[repo."))
        .map(|(start, _)| start)
        .expect("the configuration has a repository");
    &full[..at]
}

/// The daemon's state over `start`, with the scene's credentials and control.
async fn state_of(scene: &Scene, start: &Config, epoch: &str) -> Arc<crate::state::State> {
    std::fs::create_dir_all(scene.path("claude").join("projects")).unwrap();
    let identities = crate::state::open(start, epoch, EventOptions::default())
        .await
        .map_err(|(_, e)| e)
        .unwrap();
    Arc::new(crate::state::State {
        started_ms: 0,
        runners: crate::executor::provider::Runners::default(),
        identities,
        credentials: scene.credentials.clone(),
        control: scene.control.clone(),
        leases: Arc::new(crate::leases::Leases::none()),
        gh: std::path::PathBuf::from("gh"),
        blockers: std::sync::Arc::default(),
    })
}

/// The milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[cfg(feature = "web")]
fn watched_settings(
    scene: &Scene,
    start: Config,
) -> (
    Arc<crate::web::SettingsFile>,
    watch::Receiver<Arc<Config>>,
    tokio::task::JoinHandle<()>,
) {
    let baseline = config_watch::Baseline::new(start.clone());
    let (tx, rx) = watch::channel(Arc::new(start));
    let probe = Arc::new(SystemProbe::new());
    let reported = config_watch::Reported::default();
    let settings = Arc::new(crate::web::SettingsFile::new(
        scene.config_path.clone(),
        rx.clone(),
        reported.clone(),
        baseline.clone(),
        probe.clone(),
        "synthetic-operator-token",
    ));
    let watcher = config_watch::spawn(
        scene.config_path.clone(),
        tx,
        probe,
        Duration::from_millis(50),
        reported,
        baseline,
    );
    (settings, rx, watcher)
}

/// The web settings write takes effect for the first claim through the already running loop.
#[cfg(feature = "web")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repo_settings_apply_changes_the_next_claim_without_a_restart() {
    use bosun_api::{Method as _, method};
    use serde_json::json;

    let scene = Scene::new().await;
    scene.write_board(&[]);
    let start = scene.config();
    let state = state_of(&scene, &start, "settings-epoch").await;
    let (settings, rx, watcher) = watched_settings(&scene, start);
    let (options, deps) = scene.options_and_deps(None, scene.queue());
    let task = tokio::spawn(Loop::new(options, deps, rx).run());
    let settings = Some(&settings);
    let read = crate::web::read_repo_settings(
        &state,
        settings,
        method::RepoSettingsGet::NAME,
        json!({"identity": "test", "repo": "demo"}),
    )
    .await
    .unwrap();
    let applied = crate::web::apply_repo_settings(
        &state,
        settings,
        json!({"identity": "test", "repo": "demo", "revision": read["revision"], "edits": {
            "model": {"type": "set", "value": "sonnet"},
            "effort": {"type": "set", "value": "high"},
        }}),
    )
    .await
    .unwrap();
    assert_eq!(applied["reload"]["type"], "effective");

    scene.script(
        1,
        &[
            format!("argv {}", scene.path("argv1").display()),
            "commit next.txt next".to_owned(),
        ],
    );
    scene.write_board(&[card(
        1,
        "Next",
        "test -f next.txt",
        "A card claimed after apply.",
    )]);
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    assert_eq!(
        super::effort::flag_of(&scene, 1, "--model").as_deref(),
        Some("sonnet")
    );
    assert_eq!(
        super::effort::flag_of(&scene, 1, "--effort").as_deref(),
        Some("high")
    );
    drained(&scene).await;
    watcher.abort();
    task.abort();
    let _ = watcher.await;
    let _ = task.await;
    crate::state::shut_down(Arc::try_unwrap(state).unwrap().identities).await;
}

/// A confirmed identity default applies to a later claim and preserves the running claim.
#[cfg(feature = "web")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identity_model_default_hot_reloads_for_new_claims() {
    use bosun_api::{Method as _, method};
    use serde_json::json;

    let scene = Scene::new().await;
    let text = scene
        .config_text("'docs/frozen'")
        .replace(
            "[identity.test]\n",
            "[identity.test]\ndefault_preset = 'medium'\n",
        )
        .replace("model = 'opus'\n", "");
    std::fs::write(
        &scene.config_path,
        format!(
            "{text}\n[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\
         [identity.test.preset.quick]\nprovider = 'claude'\nmodel = 'haiku'\n"
        ),
    )
    .unwrap();
    let start = scene.config();
    let state = state_of(&scene, &start, "identity-default-epoch").await;
    let (settings, rx, watcher) = watched_settings(&scene, start);
    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit one.txt first".to_owned(),
        ],
    );
    scene.script(2, &["commit two.txt second".to_owned()]);
    scene.write_board(&[card(1, "First", "test -f one.txt", "An in-flight card.")]);
    let (options, deps) = scene.options_and_deps(None, scene.queue());
    let task = tokio::spawn(Loop::new(options, deps, rx).run());
    wait_file_by(&started, &SceneDeadline::new(LIMIT)).await;

    let read =
        crate::web::read_identity_default(&state, Some(&settings), json!({"identity": "test"}))
            .await
            .unwrap();
    let applied = crate::web::apply_identity_default(
        &state,
        Some(&settings),
        json!({
            "identity": "test", "revision": read["revision"],
            "default_preset": {"type": "set", "value": "quick"}
        }),
    )
    .await
    .unwrap();
    assert_eq!(applied["reload"]["type"], "effective");
    assert_eq!(applied["restart_pending"], false);
    let repo = crate::web::read_repo_settings(
        &state,
        Some(&settings),
        method::RepoSettingsGet::NAME,
        json!({"identity": "test", "repo": "demo"}),
    )
    .await
    .unwrap();
    assert_eq!(repo["effective"]["model"]["value"], "haiku");
    assert_eq!(
        repo["effective"]["model"]["source"],
        "`identity.test.preset.quick.model` (`identity.test.default_preset`)"
    );

    std::fs::write(&go, "").unwrap();
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    drained(&scene).await;
    let mut cards = scene.cards();
    cards.push(card(2, "Second", "test -f two.txt", "A later claim."));
    scene.write_board(&cards);
    assert_eq!(ended(&scene, 2, LIMIT).await, State::Done(Outcome::Pass));
    drained(&scene).await;

    let reader = scene.store.reader();
    for (n, preset, model) in [(1, "medium", "sonnet"), (2, "quick", "haiku")] {
        let snapshot = reader
            .snapshot(&ItemId::new(format!("demo#{n}")))
            .await
            .unwrap()
            .unwrap();
        let settings: serde_json::Value = serde_json::from_str(&snapshot.contract_json).unwrap();
        assert_eq!(settings["preset"], preset);
        assert_eq!(settings["session_model"], model);
    }
    watcher.abort();
    task.abort();
    let _ = watcher.await;
    let _ = task.await;
    crate::state::shut_down(Arc::try_unwrap(state).unwrap().identities).await;
}

/// The daemon starts serving `demo`, cards 1 and 2 Ready. While card 1's session runs,
/// `[repo.demo]` leaves the file: card 1 ends Needs you (`config_changed`), the loop stops and
/// `demo` is no longer served (not listed, not evaluated by heat), and card 2 is never claimed.
/// Then `[repo.demo]` comes back: a new loop starts and runs card 2 to Done, card 1 stays
/// Needs you, and `demo` is listed again (`mutant_reload_removed_stays_listed` keeps it listed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repository_removed_on_reload_stops_and_comes_back_when_configured_again() {
    let deadline = SceneDeadline::new(LIMIT);
    let scene = Scene::new().await;
    let (started, go) = (scene.path("started"), scene.path("go"));
    scene.write_board(&[
        card(1, "First", "test -f one.txt", "Item 1."),
        card(2, "Second", "test -f two.txt", "Item 2."),
    ]);
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", go.display()),
            "commit one.txt one".to_owned(),
        ],
    );
    scene.script(2, &["commit two.txt two".to_owned()]);

    let full = scene.config_text("'docs/frozen'");
    std::fs::write(&scene.config_path, &full).unwrap();
    let start = scene.config();
    assert!(start.repos.contains_key("demo"));
    let state = state_of(&scene, &start, "removal-epoch").await;

    let make = Sets(Mutex::new(
        [
            scene.options_and_deps(None, scene.queue()),
            scene.options_and_deps(None, scene.queue()),
        ]
        .into(),
    ));
    let (tx, rx) = watch::channel(Arc::new(start.clone()));
    let baseline = config_watch::Baseline::new(start.clone());
    let probe: Arc<dyn DiskProbe + Send + Sync> = Arc::new(SystemProbe::new());
    let watcher = config_watch::spawn(
        scene.config_path.clone(),
        tx,
        probe,
        Duration::from_millis(50),
        config_watch::Reported::default(),
        baseline.clone(),
    );
    let mut loops = Loops::new(Arc::new(make), rx.clone());
    loops.start_all(&start, &state);
    assert_eq!(loops.names(), ["demo"]);
    let registry = tokio::spawn(loops.run(
        state.clone(),
        rx,
        baseline,
        scene.path("state").join("bosun.token"),
    ));

    wait_file_by(&started, &deadline).await;
    std::fs::write(&scene.config_path, without_repos(&full)).unwrap();
    wait_by("card 1 to end", &deadline, async || {
        terminal(scene.state(1).await)
    })
    .await;
    assert_eq!(
        scene.state(1).await,
        Some(State::NeedsYou(Reason::ConfigChanged))
    );
    let served = &state.identities["test"];
    wait_by("demo to be no longer served", &deadline, async || {
        served.repos.snapshot().list.is_empty()
    })
    .await;
    let heat = served.heat.evaluate("test", Some("demo"), now_ms()).await;
    assert!(heat.is_err(), "{heat:?}");
    let claims: Vec<_> = scene
        .store
        .reader()
        .transitions(&ItemId::new("demo#2"))
        .await
        .unwrap()
        .into_iter()
        .filter(|t| t.cause == "claim")
        .collect();
    assert!(claims.is_empty(), "card 2 was claimed: {claims:?}");

    std::fs::write(&scene.config_path, &full).unwrap();
    wait_by("card 2 to end", &deadline, async || {
        terminal(scene.state(2).await)
    })
    .await;
    let item = scene.item(2).await.unwrap();
    assert_eq!(item.state, State::Done(Outcome::Pass), "{item:?}");
    assert_eq!((item.attempts, item.failed), (1, 0), "{item:?}");
    assert_eq!(
        scene.state(1).await,
        Some(State::NeedsYou(Reason::ConfigChanged))
    );
    let snapshot = served.repos.snapshot();
    let names: Vec<&str> = snapshot.list.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["demo"]);

    watcher.abort();
    let _ = watcher.await;
    registry.await.unwrap();
    let state = Arc::try_unwrap(state).expect("the state outlived the registry");
    crate::state::shut_down(state.identities).await;
}

/// The daemon starts with identity `test` and no repository; card 1 of `demo` is Ready, and
/// over many polls nothing serves it. Then `[repo.demo]` is added to the file: the reload
/// serves it (listed by the API, evaluated by heat) and its loop runs card 1 to Done, with the
/// reload line alone logged (`mutant_reload_add_not_started` adds nothing, so card 1 never
/// runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repository_added_on_reload_runs_its_loop_without_a_restart() {
    let deadline = SceneDeadline::new(LIMIT);
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "First", "test -f one.txt", "Item 1.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);

    let full = scene.config_text("'docs/frozen'");
    std::fs::write(&scene.config_path, without_repos(&full)).unwrap();
    let start = scene.config();
    assert!(start.repos.is_empty());
    let state = state_of(&scene, &start, "reload-epoch").await;

    let make = Once(Mutex::new(Some(
        scene.options_and_deps(None, scene.queue()),
    )));
    let (tx, rx) = watch::channel(Arc::new(start.clone()));
    let baseline = config_watch::Baseline::new(start.clone());
    let reported = config_watch::Reported::default();
    let probe: Arc<dyn DiskProbe + Send + Sync> = Arc::new(SystemProbe::new());
    let watcher = config_watch::spawn(
        scene.config_path.clone(),
        tx,
        probe,
        Duration::from_millis(50),
        reported.clone(),
        baseline.clone(),
    );
    let mut loops = Loops::new(Arc::new(make), rx.clone());
    loops.start_all(&start, &state);
    let registry = tokio::spawn(loops.run(
        state.clone(),
        rx,
        baseline,
        scene.path("state").join("bosun.token"),
    ));

    let served = &state.identities["test"];
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(scene.item(1).await.is_none(), "card 1 was taken");
        assert_eq!(served.repos.snapshot().list, []);
    }

    std::fs::write(&scene.config_path, &full).unwrap();
    wait_by("card 1 to end", &deadline, async || {
        terminal(scene.state(1).await)
    })
    .await;
    let item = scene.item(1).await.unwrap();
    assert_eq!(item.state, State::Done(Outcome::Pass), "{item:?}");
    assert_eq!((item.attempts, item.failed), (1, 0), "{item:?}");

    let snapshot = served.repos.snapshot();
    let names: Vec<&str> = snapshot.list.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["demo"]);
    assert!(snapshot.boards["demo"].is_ok());
    let heat = served.heat.evaluate("test", Some("demo"), now_ms()).await;
    assert!(heat.is_ok(), "{heat:?}");
    assert_eq!(
        reported.logged(),
        [format!(
            "bosund: {}: configuration reloaded",
            scene.config_path.display()
        )],
    );

    watcher.abort();
    let _ = watcher.await;
    registry.await.unwrap();
    let state = Arc::try_unwrap(state).expect("the state outlived the registry");
    crate::state::shut_down(state.identities).await;
}
