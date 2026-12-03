//! Post-batch checks use the real loop and process harness with synthetic recipes.

use bosun_api::notify::REPO_BATCH_RESULT;
use bosun_notify::fake;
use bosun_store::{BatchCheckCommit, BatchCheckOutcome, BatchCheckRow, BatchCheckState, Reader};
use serde_json::json;

use super::*;

mod pilot;

const LIMIT: Duration = Duration::from_secs(90);
const NOTIFY_TOKEN: &str = "synthetic-batch-notification-operator";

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
    const CHANNEL: &str = "batch-result-newest-landing";
    let mut scene = Scene::on_own_board().await;
    let log = scene.path("checked");
    configure(
        &mut scene,
        &format!("git rev-parse HEAD >> '{}'; exit 17", sh_path(&log)),
        20,
    );
    let mut api = scene.open_api().await;
    api.control = crate::control::Control::with_token(NOTIFY_TOKEN, None);
    subscribe(&api, "test", CHANNEL, REPO_BATCH_RESULT, 0).await;
    let (task, watcher) = scene.start(None);
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(starts(&log), Vec::<String>::new());
    assert_eq!(notice_count(scene.store.reader(), CHANNEL).await, 0);

    let gate = scene.path("finish-card");
    let later = format!(
        "test -f two.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&gate)
    );
    let first = stage(&scene, 1, "one.txt", "test -f one.txt");
    let second = stage(&scene, 2, "two.txt", &later);
    let third = stage(&scene, 3, "three.txt", "test -f three.txt");
    scene.write_board(&[first, second, third]);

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
    assert!(matches!(ended(&scene, 3, LIMIT).await, State::Done(_)));
    let newest = head(&scene);
    let second_sha = scene.git(&["rev-parse", "HEAD^"]);
    assert_eq!(scene.git(&["rev-parse", "HEAD^^"]), first_sha);
    wait_for("the first full check after drain", LIMIT, async || {
        !starts(&log).is_empty()
    })
    .await;
    assert_eq!(starts(&log).first(), Some(&newest));
    let failed = checked(&scene, &newest, BatchCheckState::Failed).await;
    assert_eq!(
        failed.diagnostic.as_deref(),
        Some("Full check exited with code 17")
    );
    wait_for("the exact check's notification", LIMIT, async || {
        !fake::sent(CHANNEL).is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(starts(&log), [newest]);
    assert_eq!(check(&scene, &first_sha).await, None);
    assert_eq!(check(&scene, &second_sha).await, None);
    assert_eq!(notice_count(scene.store.reader(), CHANNEL).await, 1);
    let sent = fake::sent(CHANNEL);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("post-batch verification failed after "));
    stop(task, watcher).await;
    crate::state::shut_down(api.identities).await;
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
async fn post_batch_drain_after_recovery_checks_only_the_later_landing() {
    let mut scene = Scene::on_own_board().await;
    let log = scene.path("checked");
    let release = scene.path("finish-check");
    configure(
        &mut scene,
        &format!(
            "git rev-parse HEAD >> '{}'; while [ ! -f '{}' ]; do sleep 0.1; done",
            sh_path(&log),
            sh_path(&release),
        ),
        20,
    );
    let api = scene.open_api().await;
    let repo = scene.config().repos["demo"].key.clone();
    let landing = |label| {
        scene.git(&["commit", "--allow-empty", "-m", label]);
        let sha = head(&scene);
        let write = bosun_store::Write::BatchCheckCandidate {
            repo: "demo".to_owned(),
            path: repo.clone(),
            commit: BatchCheckCommit::parse(&sha).unwrap(),
        };
        (sha, write)
    };
    // Model the writer state left by a previous executor, without spawning an orphan process.
    let (first, first_write) = landing("First fixture landing");
    let (selected, selected_write) = landing("Selected fixture landing");
    let writer = scene.store.writer();
    writer
        .write(vec![first_write, selected_write])
        .await
        .unwrap();
    let (commit, attempt) = writer
        .admit_batch_check("demo", &repo, now_ms())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(commit.as_str(), selected);
    assert_eq!(check(&scene, &first).await, None);
    assert_eq!(
        check(&scene, &selected).await.unwrap().state,
        BatchCheckState::Queued
    );
    assert!(writer.start_batch_check(&attempt, now_ms()).await.unwrap());
    let (later, later_write) = landing("Landing after capture");
    writer.write(vec![later_write]).await.unwrap();
    assert!(
        writer
            .admit_batch_check("demo", &repo, now_ms())
            .await
            .unwrap()
            .is_none()
    );
    crate::state::shut_down(api.identities).await;

    let api = scene.open_api().await;
    let interrupted = checked(&scene, &selected, BatchCheckState::Interrupted).await;
    assert!(interrupted.started_ms.is_some());
    assert!(
        scene
            .store
            .reader()
            .has_pending_batch_check("demo", &repo)
            .await
            .unwrap(),
        "startup recovery consumed the later landing"
    );
    let (task, watcher) = scene.start(None);
    checked(&scene, &later, BatchCheckState::InProgress).await;
    assert!(
        !scene
            .store
            .writer()
            .finish_batch_check(&attempt, now_ms(), BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    assert_eq!(check(&scene, &selected).await, Some(interrupted));
    assert_eq!(
        check(&scene, &later).await.unwrap().state,
        BatchCheckState::InProgress
    );
    std::fs::write(release, "").unwrap();
    checked(&scene, &later, BatchCheckState::Passed).await;
    assert_eq!(check(&scene, &first).await, None);
    assert_eq!(starts(&log), [later]);
    stop(task, watcher).await;
    crate::state::shut_down(api.identities).await;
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
async fn post_batch_verification_drains_again_after_yielding_to_new_work() {
    let mut scene = Scene::new().await;
    let log = scene.path("checked");
    let release = scene.path("release-child");
    let late = scene.path("child-survived");
    configure(
        &mut scene,
        &format!(
            "(git rev-parse HEAD >> '{}'; while [ ! -f '{}' ]; do sleep 0.1; done; touch '{}') & wait",
            sh_path(&log),
            sh_path(&release),
            sh_path(&late),
        ),
        60,
    );
    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    wait_for("the first recipe", LIMIT, async || starts(&log).len() == 1).await;
    let first = head(&scene);
    let mut cards = scene.cards();
    cards.push(stage(&scene, 2, "two.txt", "test -f two.txt"));
    scene.write_board(&cards);
    let interrupted = checked(&scene, &first, BatchCheckState::Interrupted).await;
    wait_for("the second recipe", LIMIT, async || starts(&log).len() == 2).await;
    let second = head(&scene);
    stop(task, watcher).await;
    checked(&scene, &second, BatchCheckState::Interrupted).await;
    std::fs::write(release, "").unwrap();
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(!late.exists());
    assert_eq!(check(&scene, &first).await, Some(interrupted));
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

async fn subscribe(
    api: &crate::state::State,
    identity: &str,
    channel: &str,
    event: &str,
    fail: u32,
) {
    crate::notify::dispatch(
        api,
        "notify.channel.add",
        json!({
            "operator": NOTIFY_TOKEN,
            "identity": identity,
            "name": channel,
            "kind": "fake",
            "params": {"sink": channel, "fail": fail.to_string(), "retry_after_ms": "500"},
            "events": [event],
            "min_gap_s": 0,
        }),
    )
    .await
    .unwrap();
}

async fn notice_count(reader: &Reader, channel: &str) -> i64 {
    let row = reader
        .channel_outboxes()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.name == channel)
        .unwrap();
    row.pending + row.sent + row.dropped
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notify_follow_batch_digest_honors_outbound_subscription_scope() {
    const OPTED_IN: &str = "batch-result-opted-in";
    const ATTENTION: &str = "batch-result-attention";
    const OTHER: &str = "batch-result-other-identity";
    const RAW: &str = "synthetic-raw-check-output";
    const SECRET: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    const PATH: &str = "C:/synthetic/private/checkout";
    const BODY: &str = "Synthetic private card body.";
    let mut scene = Scene::on_own_board().await;
    let other_config = scene.path("other-claude");
    std::fs::create_dir_all(other_config.join("projects")).unwrap();
    scene.config_more = format!(
        "[identity.other]\nclaude_config_dir = '{}'\ndatabase = '{}'\n",
        other_config.display(),
        scene.path("other.db").display()
    );
    let release = scene.path("release-check");
    configure(
        &mut scene,
        &format!(
            "if [ -f failed.txt ]; then echo '{RAW} {SECRET} {PATH}' >&2; exit 17; fi; \
             while [ ! -f '{}' ]; do sleep 0.1; done",
            sh_path(&release)
        ),
        30,
    );
    let mut api = scene.open_api().await;
    api.control = crate::control::Control::with_token(NOTIFY_TOKEN, None);
    subscribe(&api, "test", ATTENTION, "needs_you", 0).await;
    subscribe(&api, "test", OPTED_IN, REPO_BATCH_RESULT, 1).await;
    subscribe(&api, "other", OTHER, REPO_BATCH_RESULT, 0).await;

    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    let first = head(&scene);
    checked(&scene, &first, BatchCheckState::InProgress).await;
    assert_eq!(notice_count(scene.store.reader(), OPTED_IN).await, 0);
    std::fs::write(release, "").unwrap();
    let passed = checked(&scene, &first, BatchCheckState::Passed).await;
    assert!(passed.started_ms.is_some() && passed.ended_ms.is_some());
    assert_eq!(notice_count(scene.store.reader(), OPTED_IN).await, 1);
    assert_eq!(notice_count(scene.store.reader(), ATTENTION).await, 0);
    wait_for("the batch result after a retry", LIMIT, async || {
        !fake::sent(OPTED_IN).is_empty()
    })
    .await;
    assert_eq!(fake::sends(OPTED_IN), 2);
    assert!(
        fake::sent(OPTED_IN)[0]
            .starts_with("bosun test: repository demo: post-batch verification passed after ")
    );

    scene.script(2, &["commit failed.txt content".to_owned()]);
    scene.write_board(&[card(2, "Check fails", "test -f failed.txt", BODY)]);
    assert_eq!(ended(&scene, 2, LIMIT).await, State::Done(Outcome::Pass));
    let failed = checked(&scene, &head(&scene), BatchCheckState::Failed).await;
    assert_eq!(
        failed.diagnostic.as_deref(),
        Some("Full check exited with code 17")
    );
    wait_for("the failed batch result", LIMIT, async || {
        fake::sent(OPTED_IN).len() >= 2
    })
    .await;
    stop(task, watcher).await;

    let sent = fake::sent(OPTED_IN);
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1].starts_with("bosun test: repository demo: post-batch verification failed after ")
    );
    for private in [RAW, SECRET, PATH, BODY] {
        assert!(sent.iter().all(|message| !message.contains(private)));
    }
    assert_eq!(notice_count(scene.store.reader(), OPTED_IN).await, 2);
    assert_eq!(notice_count(scene.store.reader(), ATTENTION).await, 0);
    assert_eq!(
        notice_count(api.identities["other"].store.reader(), OTHER).await,
        0
    );
    assert_eq!(fake::sends(ATTENTION), 0);
    assert_eq!(fake::sends(OTHER), 0);
    crate::state::shut_down(api.identities).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notify_follow_batch_digest_deduplicates_a_landed_commit_across_restart_and_retry() {
    const CHANNEL: &str = "batch-result-restart";
    let mut scene = Scene::on_own_board().await;
    let log = scene.path("checks");
    configure(
        &mut scene,
        &format!("git rev-parse HEAD >> '{}'; sleep 45", sh_path(&log)),
        60,
    );
    let mut api = scene.open_api().await;
    api.control = crate::control::Control::with_token(NOTIFY_TOKEN, None);
    subscribe(&api, "test", CHANNEL, REPO_BATCH_RESULT, 0).await;
    scene.write_board(&[stage(&scene, 1, "one.txt", "test -f one.txt")]);
    let (task, watcher) = scene.start(None);
    wait_for("the full check to run", LIMIT, async || {
        starts(&log).len() == 1
    })
    .await;
    let sha = head(&scene);
    let commit = BatchCheckCommit::parse(&sha).unwrap();
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    stop(task, watcher).await;
    checked(&scene, &sha, BatchCheckState::Interrupted).await;
    wait_for("the stalled batch result", LIMIT, async || {
        !fake::sent(CHANNEL).is_empty()
    })
    .await;
    assert!(fake::sent(CHANNEL)[0].contains("post-batch verification stalled after "));

    // Model an explicit retry through the check writer, left queued when the daemon exits.
    // Startup recovery publishes the same result for that commit under its existing key.
    let run_count = scene.runs(1).await.len();
    assert!(
        scene
            .store
            .writer()
            .queue_batch_check("demo", &commit, now_ms())
            .await
            .unwrap()
            .is_some()
    );
    checked(&scene, &sha, BatchCheckState::Queued).await;
    crate::state::shut_down(api.identities).await;
    let api = scene.open_api().await;
    let recovered = checked(&scene, &sha, BatchCheckState::Interrupted).await;
    assert_eq!(recovered.started_ms, None);
    assert_eq!(notice_count(scene.store.reader(), CHANNEL).await, 1);

    let (task, watcher) = scene.start(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    stop(task, watcher).await;
    assert_eq!(check(&scene, &sha).await, Some(recovered));
    assert_eq!(starts(&log), std::slice::from_ref(&sha));
    assert_eq!(scene.runs(1).await.len(), run_count);
    assert_eq!(fake::sent(CHANNEL).len(), 1);

    // A different result after an interruption has its own row. Use a fixed five-second
    // elapsed time here to check that the notice uses precisely this attempt's timestamps.
    let writer = scene.store.writer();
    let started = now_ms() - 5_000;
    let retry = writer
        .queue_batch_check("demo", &commit, started)
        .await
        .unwrap()
        .unwrap();
    assert!(writer.start_batch_check(&retry, started).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&retry, started + 5_000, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    assert!(
        !writer
            .finish_batch_check(&retry, now_ms(), BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    checked(&scene, &sha, BatchCheckState::Passed).await;
    assert_eq!(notice_count(scene.store.reader(), CHANNEL).await, 2);
    wait_for("the retry's passing result", LIMIT, async || {
        fake::sent(CHANNEL).len() >= 2
    })
    .await;
    assert_eq!(
        fake::sent(CHANNEL)[1],
        "bosun test: repository demo: post-batch verification passed after 5s"
    );
    crate::state::shut_down(api.identities).await;
}
