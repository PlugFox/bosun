//! Post-batch checks use the real loop and process harness with synthetic recipes.

use bosun_store::{BatchCheckCommit, BatchCheckRow, BatchCheckState};

use super::*;

const LIMIT: Duration = Duration::from_secs(90);

fn configure(scene: &mut Scene, recipe: &str, seconds: u64) {
    let command = toml_edit::Value::from(recipe);
    scene.repo_more = format!("post_batch = {{ command = {command}, timeout = '{seconds}s' }}\n");
    std::fs::write(&scene.config_path, scene.config_text("'docs/frozen'")).unwrap();
}

fn stage(scene: &Scene, n: u64, file: &str, verdict: &str) -> Card {
    scene.script(n, &[format!("commit {file} content")]);
    card(n, "Synthetic work", verdict, "Commit one file.")
}

fn head(scene: &Scene) -> String {
    scene.git(&["rev-parse", "HEAD"])
}

async fn check(scene: &Scene, sha: &str) -> Option<BatchCheckRow> {
    scene
        .store
        .reader()
        .batch_checks(&scene.name, &BatchCheckCommit::parse(sha).unwrap())
        .await
        .unwrap()
        .check
}

async fn checked(scene: &Scene, sha: &str, state: BatchCheckState) -> BatchCheckRow {
    let mut row = None;
    wait_for("the expected post-batch state", LIMIT, async || {
        row = check(scene, sha).await;
        row.as_ref().is_some_and(|r| r.state == state)
    })
    .await;
    row.unwrap()
}

fn starts(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn stop(task: JoinHandle<()>, watcher: JoinHandle<()>) {
    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(scaled(LIMIT), task)
        .await
        .expect("the executor stopped")
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_waits_for_a_drained_queue() {
    let mut scene = Scene::with_worktrees(None).await;
    let log = scene.path("checked");
    configure(
        &mut scene,
        &format!("git rev-parse HEAD >> '{}'", sh_path(&log)),
        20,
    );
    let gate = scene.path("finish-card");
    let later = format!(
        "test -f two.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&gate)
    );
    let first = stage(&scene, 1, "one.txt", "test -f one.txt");
    let second = stage(&scene, 2, "two.txt", &later);
    scene.write_board(&[first, second]);
    let (task, watcher) = scene.start(None);

    assert!(matches!(ended(&scene, 1, LIMIT).await, State::Done(_)));
    let first_sha = head(&scene);
    wait_for("the second card's verdict", LIMIT, async || {
        scene.state(2).await == Some(State::Verifying)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(check(&scene, &first_sha).await, None);
    assert_eq!(starts(&log), Vec::<String>::new());

    std::fs::write(gate, "").unwrap();
    assert!(matches!(ended(&scene, 2, LIMIT).await, State::Done(_)));
    let second_sha = head(&scene);
    checked(&scene, &first_sha, BatchCheckState::Passed).await;
    checked(&scene, &second_sha, BatchCheckState::Passed).await;
    assert_eq!(starts(&log), [first_sha, second_sha]);
    stop(task, watcher).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_ignores_opt_out_and_manual_idle_commits() {
    let mut scene = Scene::new().await;
    assert!(scene.config().repos["demo"].post_batch.is_none());
    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    assert!(matches!(ended(&scene, 1, LIMIT).await, State::Done(_)));
    let off = head(&scene);
    stop(task, watcher).await;

    configure(&mut scene, "exit 0", 20);
    scene.git(&["commit", "--allow-empty", "-m", "Manual"]);
    let manual = head(&scene);
    let (task, watcher) = scene.start(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(check(&scene, &off).await, None);
    assert_eq!(check(&scene, &manual).await, None);
    stop(task, watcher).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_requires_a_fresh_poll_after_restart() {
    let mut scene = Scene::new().await;
    configure(&mut scene, "test -f one.txt", 20);
    let gate = scene.path("finish-card");
    let verdict = format!(
        "test -f one.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&gate)
    );
    scene.write_board(&[stage(&scene, 1, "one.txt", &verdict)]);
    let (task, watcher) = scene.start(None);
    wait_for("the card's verdict", LIMIT, async || {
        scene.state(1).await == Some(State::Verifying)
    })
    .await;
    scene.control.pause("test", Some("demo"));
    std::fs::write(gate, "").unwrap();
    assert!(matches!(ended(&scene, 1, LIMIT).await, State::Done(_)));
    let sha = head(&scene);
    assert_eq!(check(&scene, &sha).await, None);
    stop(task, watcher).await;

    let cards = scene.cards();
    std::fs::write(&scene.board, "card = [").unwrap();
    let (task, watcher) = scene.start(None);
    scene.control.resume("test", Some("demo"), now_ms());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(check(&scene, &sha).await, None);
    scene.write_board(&cards);
    checked(&scene, &sha, BatchCheckState::Passed).await;
    stop(task, watcher).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_leases_the_build_and_checks_the_landed_revision() {
    use crate::leases::{Holder, Leases, Request};

    let mut scene = Scene::with_worktrees(None).await;
    let build = scene.path("build");
    std::fs::create_dir(&build).unwrap();
    scene.worktree_more = format!(
        ", shared_build = {{ dir = '{}', resource = 'target', env = 'BUILD_DIR_FOR_TEST' }}",
        sh_path(&build)
    );
    scene.config_more = "[resource.target]\nkind = 'build-dir'\ncapacity = 1\n".to_owned();
    configure(
        &mut scene,
        "test -n \"$BUILD_DIR_FOR_TEST\" && test ! -e manual.txt && test -z \"$(git remote)\" \
         || exit 42; touch \"$BUILD_DIR_FOR_TEST/verified\"; \
         if [ -f change-head.txt ]; then git checkout -q --detach HEAD^; fi",
        20,
    );
    let leases = Arc::new(Leases::new(&scene.config(), &scene.path("lease.json")).unwrap());
    scene.leases = Some(leases.clone());
    let gate = scene.path("finish-card");
    let verdict = format!(
        "test -f one.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&gate)
    );
    scene.write_board(&[stage(&scene, 1, "one.txt", &verdict)]);
    let (task, watcher) = scene.start(None);
    wait_for("the card's verdict", LIMIT, async || {
        scene.state(1).await == Some(State::Verifying)
    })
    .await;
    scene.control.pause("test", Some("demo"));
    std::fs::write(gate, "").unwrap();
    assert!(matches!(ended(&scene, 1, LIMIT).await, State::Done(_)));
    let landed = head(&scene);
    let other = Holder::Item(ItemId::new("other#1"));
    tokio::time::timeout(
        scaled(LIMIT),
        leases.acquire(Request {
            holder: other.clone(),
            names: vec!["target".to_owned()],
            repo: "other".to_owned(),
            identity: "test".to_owned(),
            writer: None,
        }),
    )
    .await
    .unwrap()
    .unwrap();

    std::fs::write(scene.repo.join("manual.txt"), "").unwrap();
    scene.git(&["add", "manual.txt"]);
    scene.git(&["commit", "-m", "Manual"]);
    let manual = head(&scene);
    scene.control.resume("test", Some("demo"), now_ms());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(check(&scene, &landed).await, None);
    assert!(!build.join("verified").exists());
    assert!(leases.release(&other).await);
    checked(&scene, &landed, BatchCheckState::Passed).await;
    assert!(build.join("verified").is_file());
    assert_eq!(check(&scene, &manual).await, None);

    // The recipe deliberately switches HEAD before exiting 0. The pass must be refused.
    scene.git(&["rm", "manual.txt"]);
    scene.git(&["commit", "-m", "Remove the manual file"]);
    let mut cards = scene.cards();
    cards.push(stage(
        &scene,
        2,
        "change-head.txt",
        "test -f change-head.txt",
    ));
    scene.write_board(&cards);
    assert!(matches!(ended(&scene, 2, LIMIT).await, State::Done(_)));
    let changed = head(&scene);
    checked(&scene, &changed, BatchCheckState::Failed).await;
    let history = scene
        .store
        .reader()
        .batch_checks("demo", &BatchCheckCommit::parse(&changed).unwrap())
        .await
        .unwrap();
    assert_eq!(
        history.last_successful_commit.as_deref(),
        Some(landed.as_str())
    );
    assert_eq!(head(&scene), changed);
    stop(task, watcher).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_does_not_repeat_an_interrupted_commit_after_restart() {
    let mut scene = Scene::new().await;
    let log = scene.path("checked");
    configure(
        &mut scene,
        &format!(
            "git rev-parse HEAD >> '{}'; if [ ! -f two.txt ]; then sleep 45; fi",
            sh_path(&log)
        ),
        60,
    );
    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    wait_for("the first recipe", LIMIT, async || starts(&log).len() == 1).await;
    let first = head(&scene);
    scene.control.pause("test", Some("demo"));
    checked(&scene, &first, BatchCheckState::Interrupted).await;
    stop(task, watcher).await;

    // A paused restart still sees the landing, but should never start its recipe a second time.
    let (task, watcher) = scene.start(None);
    scene.control.resume("test", Some("demo"), now_ms());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(starts(&log), std::slice::from_ref(&first));
    assert_eq!(
        check(&scene, &first).await.unwrap().state,
        BatchCheckState::Interrupted
    );

    let mut cards = scene.cards();
    cards.push(stage(&scene, 2, "two.txt", "test -f two.txt"));
    scene.write_board(&cards);
    assert!(matches!(ended(&scene, 2, LIMIT).await, State::Done(_)));
    let second = head(&scene);
    checked(&scene, &second, BatchCheckState::Passed).await;
    assert_eq!(starts(&log), [first, second]);
    stop(task, watcher).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_yields_to_new_work_and_stops_on_shutdown() {
    let mut scene = Scene::new().await;
    let log = scene.path("checked");
    configure(
        &mut scene,
        &format!("git rev-parse HEAD >> '{}'; sleep 45", sh_path(&log)),
        60,
    );
    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    wait_for("the first recipe", LIMIT, async || starts(&log).len() == 1).await;
    let first = head(&scene);
    let mut cards = scene.cards();
    cards.push(stage(&scene, 2, "two.txt", "test -f two.txt"));
    scene.write_board(&cards);
    checked(&scene, &first, BatchCheckState::Interrupted).await;
    wait_for("the second recipe", LIMIT, async || starts(&log).len() == 2).await;
    let second = head(&scene);
    stop(task, watcher).await;
    checked(&scene, &second, BatchCheckState::Interrupted).await;
    assert_eq!(starts(&log), [first, second]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_batch_verification_times_out_the_tree_and_redacts_failures() {
    let mut scene = Scene::new().await;
    let late = scene.path("late");
    configure(
        &mut scene,
        &format!(
            "if [ -f healthy.txt ]; then exit 0; fi; \
             if [ -f failed.txt ]; then echo synthetic-private >&2; exit 17; fi; \
             (sleep 3; touch '{}') & wait",
            sh_path(&late)
        ),
        1,
    );
    scene.write_board(&[stage(&scene, 1, "slow.txt", "test -f slow.txt")]);
    let (task, watcher) = scene.start(None);
    assert!(matches!(ended(&scene, 1, LIMIT).await, State::Done(_)));
    let timed_out = checked(&scene, &head(&scene), BatchCheckState::Failed).await;
    assert_eq!(
        timed_out.diagnostic.as_deref(),
        Some("Full check timed out")
    );

    let mut cards = scene.cards();
    cards.push(stage(&scene, 2, "failed.txt", "test -f failed.txt"));
    scene.write_board(&cards);
    assert!(matches!(ended(&scene, 2, LIMIT).await, State::Done(_)));
    let failed = checked(&scene, &head(&scene), BatchCheckState::Failed).await;
    assert_eq!(
        failed.diagnostic.as_deref(),
        Some("Full check exited with code 17")
    );

    let mut cards = scene.cards();
    cards.push(stage(&scene, 3, "healthy.txt", "test -f healthy.txt"));
    scene.write_board(&cards);
    assert!(matches!(ended(&scene, 3, LIMIT).await, State::Done(_)));
    checked(&scene, &head(&scene), BatchCheckState::Passed).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!late.exists());
    stop(task, watcher).await;
}
