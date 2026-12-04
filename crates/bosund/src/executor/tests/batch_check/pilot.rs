//! A local pilot with two repositories in one identity and a separate identity's inbox.

use std::fs;
use std::process::Stdio;

use bosun_api::rpc::code;
use bosun_api::{
    BatchCheckParams, BatchCheckState as CheckState, CurrentBatchCheckParams,
    CurrentBatchCheckState, method,
};
use bosun_client::{Client, Endpoint, framing};
use bosun_store::{CardActor, CardColumn, CardOrigin, NewCard, WorktreeState, Write};
use serde_json::Value;
use tokio::io::BufReader;
use tokio::sync::oneshot;

use super::super::worktrees::{closed, root_entries, rows};
use super::*;
use crate::state::{self, State as Daemon};
#[cfg(feature = "web")]
use crate::web::tests::{read_rpc, with_rpc_server};

const CHANNEL: &str = "two-repository-pilot-results";
const OTHER_CHANNEL: &str = "two-repository-pilot-other";
const OTHER_TITLE: &str = "Private synthetic inbox card";

async fn pilot() -> (Scene, Scene, Arc<Daemon>) {
    let mut a = Scene::on_own_board().await;
    let mut b = Scene::on_own_board().await;
    b.name = "sibling".to_owned();
    a.identity_more = "github_host = 'pilot.invalid'".to_owned();
    for scene in [&mut a, &mut b] {
        scene.enable_worktrees();
        let url = format!("https://pilot.invalid/synthetic-owner/{}.git", scene.name);
        scene.git(&["remote", "set-url", "origin", &url]);
        scene.git(&["config", "protocol.https.allow", "never"]);
    }
    b.git(&["commit", "--allow-empty", "-m", "Separate fixture B base"]);
    let other_home = a.path("other-claude");
    fs::create_dir_all(other_home.join("projects")).unwrap();
    a.config_more = format!(
        "{}[identity.other]\nclaude_config_dir = '{}'\ndatabase = '{}'\n",
        b.repo_config_text("'docs/frozen'"),
        other_home.display(),
        a.path("other.db").display(),
    );
    let log = a.path("checked");
    configure(
        &mut a,
        &format!(
            "test -f first.txt && test -f second.txt && git rev-parse HEAD >> '{}'",
            sh_path(&log),
        ),
        20,
    );
    b.config_path.clone_from(&a.config_path);
    let mut api = a.open_api().await;
    api.control = crate::control::Control::with_token(NOTIFY_TOKEN, None);
    a.control = api.control.clone();
    b.control = api.control.clone();
    b.use_store(&api.identities["test"].store).await;
    api.identities["other"]
        .store
        .writer()
        .write(vec![Write::CardCreated(NewCard {
            key: "pilot-inbox".to_owned(),
            id: Some(90),
            repo: String::new(),
            title: OTHER_TITLE.to_owned(),
            body: "Synthetic values belonging to the other identity.".to_owned(),
            column: CardColumn::Backlog,
            labels: Vec::new(),
            origin: CardOrigin::Import,
            origin_key: None,
            actor: CardActor::User,
            at_ms: now_ms(),
        })])
        .await
        .unwrap();
    (a, b, Arc::new(api))
}

#[tokio::test]
async fn board_batch_status_agrees_with_the_native_view_of_two_repositories() {
    let (a, b, api) = pilot().await;
    let passed = head(&a);
    a.git(&["commit", "--allow-empty", "-m", "Unchecked fixture tip"]);
    let tip = head(&a);
    let sibling_tip = head(&b);
    let at = now_ms();
    let writer = a.store.writer();
    let attempt = writer
        .queue_batch_check(&a.name, &BatchCheckCommit::parse(&passed).unwrap(), at)
        .await
        .unwrap()
        .unwrap();
    assert!(writer.start_batch_check(&attempt, at + 1).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&attempt, at + 2, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );

    with_pilot_api(&api, &a, async |endpoint| {
        let replies = mcp_calls(
            &a,
            endpoint,
            "test",
            "board_batch_status",
            [
                json!({"repo": "demo"}),
                json!({"repo": "demo", "commit": passed.to_ascii_uppercase()}),
                json!({"repo": "sibling"}),
                json!({"repo": "sibling", "commit": passed}),
                json!({"repo": "unconfigured"}),
                json!({"repo": "demo", "commit": "abc123"}),
                json!({"repo": "demo", "identity": "other"}),
            ],
        )
        .await;
        let mut client = Client::connect(endpoint).await.unwrap();
        for (index, repo, sha, state) in [
            (0, "demo", &tip, CurrentBatchCheckState::Unchecked),
            (2, "sibling", &sibling_tip, CurrentBatchCheckState::Disabled),
        ] {
            let native = client
                .call::<method::StatusBatchCheckCurrent>(&CurrentBatchCheckParams {
                    identity: "test".to_owned(),
                    repo: repo.to_owned(),
                })
                .await
                .unwrap();
            assert_eq!(native.current_commit.as_ref(), Some(sha));
            assert_eq!(native.state, state);
            assert!(native.check.is_none());
            let mut expected = json!({"repo": repo, "commit": sha, "state": native.state});
            if repo == "demo" {
                let last_pass = native.last_successful_commit.unwrap();
                assert_eq!(last_pass, passed);
                expected["last_successful_commit"] = json!(last_pass);
            } else {
                assert!(native.last_successful_commit.is_none());
            }
            assert_eq!(replies[index]["result"]["structuredContent"], expected);
        }
        for (index, repo) in [(1, "demo"), (3, "sibling")] {
            let native = client
                .call::<method::StatusBatchCheck>(&BatchCheckParams {
                    identity: "test".to_owned(),
                    repo: repo.to_owned(),
                    commit: passed.clone(),
                })
                .await
                .unwrap();
            assert_eq!(native.commit, passed);
            let mut expected = json!({
                "repo": repo, "commit": native.commit, "state": {"type": "unchecked"}
            });
            if repo == "demo" {
                let check = native.check.unwrap();
                assert_eq!(check.commit, passed);
                assert_eq!(check.state, CheckState::Passed);
                expected["state"] = json!(CurrentBatchCheckState::Checked);
                expected["check"] = json!({
                    "state": check.state, "queued_ms": check.queued_ms,
                    "started_ms": check.started_ms, "ended_ms": check.ended_ms,
                });
                expected["last_successful_commit"] = json!(native.last_successful_commit.unwrap());
            } else {
                assert!(native.check.is_none() && native.last_successful_commit.is_none());
            }
            assert_eq!(replies[index]["result"]["structuredContent"], expected);
        }
        assert_eq!(replies[4]["result"]["isError"], true);
        assert!(replies[4]["result"].get("structuredContent").is_none());
        for refusal in &replies[5..] {
            assert_eq!(error_code(refusal), Some(i64::from(code::INVALID_PARAMS)));
        }
    })
    .await;
    state::shut_down(Arc::try_unwrap(api).unwrap().identities).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_repository_pilot_lands_and_reports_only_in_the_selected_repository() {
    let (a, b, api) = pilot().await;
    subscribe(&api, "test", CHANNEL, REPO_BATCH_RESULT, 0).await;
    subscribe(&api, "other", OTHER_CHANNEL, REPO_BATCH_RESULT, 0).await;
    let base_a = head(&a);
    a.git(&["branch", "pilot-rollback", &base_a]);
    let base_b = head(&b);
    let kept = b.worktree_root().join("operator-tree");
    b.git(&[
        "worktree",
        "add",
        "--detach",
        kept.to_str().unwrap(),
        &base_b,
    ]);
    let worktrees_b = b.git(&["worktree", "list", "--porcelain"]);
    let gate = a.path("release-second-verdict");
    let verdict = format!(
        "test -f second.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&gate),
    );
    a.write_board(&[
        stage(&a, 1, "first.txt", "test -f first.txt"),
        stage(&a, 2, "second.txt", &verdict),
    ]);
    b.write_board(&[stage(&b, 3, "sibling.txt", "test -f sibling.txt")]);
    b.control.pause("test", Some(&b.name));
    let a_tasks = a.start(None);
    let b_tasks = b.start(None);

    assert_eq!(ended(&a, 1, LIMIT).await, State::Done(Outcome::Pass));
    let first = head(&a);
    wait_for("the second pilot card's verdict", LIMIT, async || {
        a.state(2).await == Some(State::Verifying)
    })
    .await;
    assert_eq!(starts(&a.path("checked")), Vec::<String>::new());
    assert_eq!(check(&a, &first).await, None);
    assert_eq!(notice_count(a.store.reader(), CHANNEL).await, 0);
    fs::write(gate, "").unwrap();
    assert_eq!(ended(&a, 2, LIMIT).await, State::Done(Outcome::Pass));
    let landed = head(&a);
    checked(&a, &landed, BatchCheckState::Passed).await;
    assert_eq!(
        a.git(&["rev-parse", "HEAD^", "HEAD^^"]),
        format!("{first}\n{base_a}")
    );
    assert_eq!(a.git(&["rev-parse", "pilot-rollback"]), base_a);
    assert_eq!(check(&a, &first).await, None);
    assert_eq!(head(&b), base_b);
    assert_eq!(b.git(&["worktree", "list", "--porcelain"]), worktrees_b);
    assert!(!b.repo.join("first.txt").exists() && !b.repo.join("second.txt").exists());
    assert_eq!(b.state(3).await, None);
    assert_eq!(b.cards()[0].column, Column::Ready);
    for card in [1, 2] {
        assert_cleaned(&a, card).await;
    }
    assert_eq!(root_entries(&a), [workspace::CLONE]);
    drained(&a).await;
    #[cfg(feature = "web")]
    verify_web(&api, &a, &landed, &base_b).await;
    verify_local_reads(&api, &a, &landed, &base_b).await;

    // The sibling now lands its own card with a subscribed sink and no post-batch recipe.
    b.control.resume("test", Some(&b.name), now_ms());
    assert_eq!(ended(&b, 3, LIMIT).await, State::Done(Outcome::Pass));
    assert_eq!(b.git(&["rev-parse", "HEAD^"]), base_b);
    assert!(b.repo.join("sibling.txt").exists());
    assert!(!a.repo.join("sibling.txt").exists());
    assert_eq!(head(&a), landed);
    assert_cleaned(&b, 3).await;
    assert_eq!(root_entries(&b), [workspace::CLONE, "operator-tree"]);
    assert!(kept.join("README.md").is_file());
    drained(&b).await;
    assert_eq!(b.cards()[0].column, Column::Done);
    stop(a_tasks.0, a_tasks.1).await;
    stop(b_tasks.0, b_tasks.1).await;

    let history = b
        .store
        .reader()
        .batch_checks(&b.name, &BatchCheckCommit::parse(&head(&b)).unwrap())
        .await
        .unwrap();
    assert!(history.check.is_none() && history.last_attempt.is_none());
    assert!(
        !b.store
            .reader()
            .has_pending_batch_check(&b.name, &b.config().repos[&b.name].key)
            .await
            .unwrap()
    );
    assert_eq!(starts(&a.path("checked")), [landed]);
    assert_notices(&api).await;
    state::shut_down(Arc::try_unwrap(api).unwrap().identities).await;
}

async fn assert_notices(api: &Daemon) {
    wait_for("the pilot's fake batch notice", LIMIT, async || {
        !fake::sent(CHANNEL).is_empty()
    })
    .await;
    assert_eq!(
        notice_count(api.identities["test"].store.reader(), CHANNEL).await,
        1
    );
    let sent = fake::sent(CHANNEL);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("bosun test: repository demo: post-batch verification passed"));
    assert_eq!(fake::sends(OTHER_CHANNEL), 0);
    assert_eq!(
        notice_count(api.identities["other"].store.reader(), OTHER_CHANNEL).await,
        0
    );
}

async fn assert_cleaned(scene: &Scene, card: u64) {
    closed(scene, card).await;
    let rows = rows(scene, card).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, WorktreeState::Removed);
    let path = Path::new(&rows[0].path);
    assert!(
        path.starts_with(scene.worktree_root()) && !path.exists(),
        "{path:?}"
    );
}

#[cfg(feature = "web")]
async fn verify_web(api: &Arc<Daemon>, a: &Scene, landed: &str, base_b: &str) {
    let config = a.config();
    for repo in ["demo", "sibling"] {
        api.identities["test"]
            .commits
            .observe_tip(repo, &config.repos[repo])
            .await;
    }
    with_rpc_server(api, config, async |addr, token| {
        let progress = async |identity, repo| {
            let reply = read_rpc(
                addr,
                token,
                "status.overview",
                json!({
                    "identity": identity, "progress_repo": repo,
                }),
            )
            .await;
            assert!(reply.get("result").is_some(), "{reply}");
            reply["result"]["progress"].clone()
        };
        let a = progress("test", "demo").await;
        assert_eq!(a["repo"], "demo");
        let check = &a["batch_verification"];
        assert_eq!(check["current_commit"], landed);
        assert_eq!(check["enabled"], true);
        assert_eq!(check["check"]["commit"], landed);
        assert_eq!(check["check"]["state"]["type"], "passed");
        assert_eq!(check["last_attempt"], check["check"]);
        assert_eq!(check["last_successful_commit"], landed);

        let b = progress("test", "sibling").await;
        assert_eq!(b["repo"], "sibling");
        assert_eq!(
            b["batch_verification"],
            json!({
                "enabled": false, "current_commit": base_b,
                "check": null, "last_attempt": null, "last_successful_commit": null,
            }),
            "fixture B must have no batch check history"
        );
        assert!(progress("other", "demo").await.is_null());

        let show = async |identity| {
            read_rpc(
                addr,
                token,
                "card.show",
                json!({"identity": identity, "card": 90}),
            )
            .await
        };
        assert_eq!(show("other").await["result"]["title"], OTHER_TITLE);
        assert_eq!(
            error_code(&show("test").await),
            Some(i64::from(code::NOT_FOUND))
        );
    })
    .await;
}

async fn with_pilot_api(api: &Arc<Daemon>, a: &Scene, read: impl AsyncFnOnce(&Endpoint)) {
    let local = a.path("pilot-api");
    fs::create_dir(&local).unwrap();
    let endpoint = scene_endpoint(&local);
    let listener = crate::listen::claim(&endpoint).await.unwrap();
    let (stop, stopped) = oneshot::channel();
    tokio::join!(
        state::serve(listener, api, async {
            let _ = stopped.await;
        }),
        async {
            read(&endpoint).await;
            stop.send(()).unwrap();
        }
    );
}

async fn verify_local_reads(api: &Arc<Daemon>, a: &Scene, landed: &str, base_b: &str) {
    with_pilot_api(api, a, async |endpoint| {
        let replies = mcp_calls(
            a,
            endpoint,
            "test",
            "board_page_cards",
            [
                json!({"repo": "demo"}),
                json!({"repo": "sibling"}),
                json!({}),
                json!({"identity": "other"}),
            ],
        )
        .await;
        for (reply, identity, cards) in [
            (&replies[0], "test", &[1, 2][..]),
            (&replies[1], "test", &[3][..]),
            (&replies[2], "test", &[1, 2, 3][..]),
        ] {
            assert_page(reply, identity, cards);
        }
        assert_eq!(
            error_code(&replies[3]),
            Some(i64::from(code::INVALID_PARAMS))
        );
        let other = mcp_calls(
            a,
            endpoint,
            "other",
            "board_page_cards",
            [json!({}), json!({"repo": "demo"})],
        )
        .await;
        assert_page(&other[0], "other", &[90]);
        assert_eq!(
            other[0]["result"]["structuredContent"]["rows"][0]["title"],
            OTHER_TITLE
        );
        assert_page(&other[1], "other", &[]);
        verify_batch_rpc(endpoint, landed, base_b).await;
    })
    .await;
}

async fn verify_batch_rpc(endpoint: &Endpoint, landed: &str, base_b: &str) {
    let mut client = Client::connect(endpoint).await.unwrap();
    let mut params = BatchCheckParams {
        identity: "test".to_owned(),
        repo: "demo".to_owned(),
        commit: landed.to_owned(),
    };
    let a = client
        .call::<method::StatusBatchCheck>(&params)
        .await
        .unwrap();
    assert_eq!(a.last_successful_commit.as_deref(), Some(landed));
    assert_eq!(a.last_attempt, a.check);
    let exact = a.check.unwrap();
    assert_eq!(exact.commit, landed);
    assert_eq!(exact.state, CheckState::Passed);

    params.repo = "sibling".to_owned();
    params.commit = base_b.to_owned();
    let b = client
        .call::<method::StatusBatchCheck>(&params)
        .await
        .unwrap();
    assert!(b.check.is_none());
    assert_eq!(
        b.last_attempt, None,
        "fixture B must have no batch check history"
    );
    assert!(b.last_successful_commit.is_none());

    params.identity = "other".to_owned();
    let error = client
        .call::<method::StatusBatchCheck>(&params)
        .await
        .unwrap_err();
    assert!(matches!(error, bosun_client::Error::Rpc(error) if error.code == code::NOT_FOUND));
}

fn assert_page(reply: &Value, identity: &str, cards: &[u64]) {
    let page = &reply["result"]["structuredContent"];
    assert_eq!(page["identity"], identity, "{reply}");
    assert_eq!(page["total"], cards.len());
    let mut ids: Vec<_> = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["card"].as_u64().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, cards);
}

async fn mcp_calls(
    scene: &Scene,
    endpoint: &Endpoint,
    identity: &str,
    tool: &str,
    calls: impl IntoIterator<Item = Value>,
) -> Vec<Value> {
    let mut command = Command::new(&scene.mcp);
    without_session(&mut command)
        .current_dir(scene.dir.path())
        .args(["board", "--identity", identity, "--endpoint"])
        .arg(endpoint.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(scaled(LIMIT), async {
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut replies = Vec::new();
        for (id, arguments) in calls.into_iter().enumerate() {
            framing::write_message(
                &mut input,
                &json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": tool, "arguments": arguments},
                }),
            )
            .await
            .unwrap();
            let line = framing::read_line(&mut output)
                .await
                .unwrap()
                .expect("MCP response");
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], id);
            replies.push(reply);
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
        replies
    })
    .await
    .expect("the local stdio MCP completed")
}
