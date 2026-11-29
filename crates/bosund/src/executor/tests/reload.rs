//! The reload of #10 against the registry ([`crate::loops::Loops::run`]) and a real
//! [`crate::state::State`]: a repository added to the configuration under an identity the
//! daemon serves is served, and its loop runs, without a daemon restart.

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
    std::fs::write(&scene.config_path, &full[..at]).unwrap();
    let start = scene.config();
    assert!(start.repos.is_empty());

    std::fs::create_dir_all(scene.path("claude").join("projects")).unwrap();
    let identities = crate::state::open(&start, "reload-epoch", EventOptions::default())
        .await
        .map_err(|(_, e)| e)
        .unwrap();
    let state = Arc::new(crate::state::State {
        started_ms: 0,
        identities,
        credentials: scene.credentials.clone(),
        control: scene.control.clone(),
        leases: Arc::new(crate::leases::Leases::none()),
        gh: std::path::PathBuf::from("gh"),
        blockers: std::sync::Arc::default(),
    });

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
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let heat = served.heat.evaluate("test", Some("demo"), now).await;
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
