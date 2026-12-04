//! The daemon startup and scheduler across a process restart, using only its local board.

use std::num::NonZeroU16;
use std::process::{Child, Stdio};

use bosun_api::{CardLinkRole, CardNewParams, CardShowParams, IdentityParams, PauseParams, method};
use bosun_client::{Client, Endpoint};

use super::*;

const ROOT: &str = "BOSUN_TEST_DURABLE_PAUSE_ROOT";
const ENDPOINT: &str = "BOSUN_TEST_DURABLE_PAUSE_ENDPOINT";
const CHILD: &str = "executor::tests::durable_pause::daemon_process";
const PATIENCE: Duration = Duration::from_secs(60);
const VERDICT: &str = "verdict = 'test -f result.txt'";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_process() {
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        return;
    };
    let endpoint = Endpoint::new(std::env::var_os(ENDPOINT).unwrap());
    let config_path = root.join("config.toml");
    let config = bosun_config::load(&config_path, &SystemProbe::new()).unwrap();
    // The packaged smoke login probe uses a synthetic host and makes no network call.
    crate::synthetic_smoke::enable(NonZeroU16::MIN);
    crate::state::run(
        config,
        config_path,
        endpoint,
        root.join("operator.token"),
        async {
            while !root.join("stop").exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        },
    )
    .await
    .unwrap();
}

struct Daemon(Child);

impl Daemon {
    #[allow(
        clippy::disallowed_methods,
        reason = "starts this test's isolated daemon"
    )]
    async fn start(scene: &Scene, endpoint: &Endpoint) -> (Self, Client, String) {
        let programs = std::env::var_os("PATH").unwrap_or_default();
        let paths = [
            scene.path("bin"),
            bosun_mcp().parent().unwrap().to_owned(),
            bosun_shim().parent().unwrap().to_owned(),
        ];
        let path = std::env::join_paths(paths.into_iter().chain(std::env::split_paths(&programs)))
            .unwrap();
        let daemon = Self(
            without_session(&mut Command::new(std::env::current_exe().unwrap()))
                .args([CHILD, "--exact", "--nocapture"])
                .env(ROOT, scene.dir.path())
                .env(ENDPOINT, endpoint.path())
                .env("PATH", path)
                .env("PATHEXT", ".EXE;.CMD;.BAT;.COM")
                .env("GIT_CONFIG_GLOBAL", &scene.gitconfig)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut client = None;
        wait_for("the daemon's hello", PATIENCE, async || {
            client = Client::connect(endpoint).await.ok();
            client.is_some()
        })
        .await;
        let operator = std::fs::read_to_string(scene.path("operator.token")).unwrap();
        (daemon, client.unwrap(), operator.trim().to_owned())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn new_card(
    client: &mut Client,
    operator: &str,
    repo: &str,
    column: &str,
    recipe: &str,
) -> u64 {
    client
        .call::<method::CardNew>(&CardNewParams {
            identity: "test".to_owned(),
            operator: operator.to_owned(),
            repo: Some(repo.to_owned()),
            title: "Synthetic card".to_owned(),
            body: format!("Do the synthetic work.\n\n```bosun\n{recipe}\n```\n"),
            labels: Vec::new(),
            column: column.to_owned(),
            issue: None,
            role: CardLinkRole::Refs,
        })
        .await
        .unwrap()
        .card
}

async fn wait_for_planned_blocker(
    client: &mut Client,
    repo: &str,
    card: u64,
    ready: &CardShowParams,
) {
    let item = format!("{repo}#{card}");
    wait_for(
        "the daemon to plan the Ready card with a blocker",
        PATIENCE,
        async || {
            let before = client.call::<method::CardShow>(ready).await.unwrap();
            assert_eq!(
                before.state, None,
                "the first Ready card was claimed after restart"
            );
            let status = client
                .call::<method::StatusOverview>(&IdentityParams {
                    identity: "test".to_owned(),
                })
                .await
                .unwrap();
            status
                .repos
                .iter()
                .find(|row| row.repo == repo)
                .unwrap()
                .waiting
                .iter()
                .any(|waiting| waiting.item == item)
        },
    )
    .await;
}

async fn wait_for_done(client: &mut Client, card: &CardShowParams, what: &str) {
    wait_for(what, PATIENCE, async || {
        client
            .call::<method::CardShow>(card)
            .await
            .unwrap()
            .row
            .column
            == "Done"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_operator_pause_survives_restart_before_the_first_eligible_claim() {
    restart_with_pause(None).await;
}

#[cfg(feature = "web")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ready_wait_reason_reports_a_restored_manual_pause_before_any_claim() {
    restart_with_pause(Some(web_address())).await;
}

#[cfg(feature = "web")]
fn web_address() -> std::net::SocketAddr {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
}

async fn prepare_daemon(scene: &mut Scene) -> Endpoint {
    scene.git(&[
        "remote",
        "set-url",
        "origin",
        "https://board-smoke.invalid/synthetic-owner/demo.git",
    ]);
    let config = scene
        .config_text("'docs/frozen'")
        .replace(
            "[identity.test]",
            "[identity.test]\ngithub_host = 'board-smoke.invalid'",
        )
        .replace(
            &format!("github_login = '{LOGIN}'"),
            "github_login = 'board-fixture'",
        );
    std::fs::write(&scene.config_path, config).unwrap();
    scene.agent();
    scene.close_owned_store().await;
    let daemon_dir = scene.path("daemon");
    std::fs::create_dir(&daemon_dir).unwrap();
    scene_endpoint(&daemon_dir)
}

#[cfg(feature = "web")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_repo_pause_resume_finishes_active_work_and_survives_restart() {
    use crate::web::tests::{read_rpc, session_rpc};
    use bosun_api::CardMoveParams;
    use serde_json::json;

    let mut scene = Scene::on_own_board().await;
    let addr = web_address();
    scene.config_more = format!("[daemon]\nweb_port = {}\n", addr.port());
    let endpoint = prepare_daemon(&mut scene).await;
    let token_path = bosun_client::operator::web_path(&scene.path("operator.token"));
    let (first, mut client, operator) = Daemon::start(&scene, &endpoint).await;
    let active = new_card(&mut client, &operator, "demo", "Backlog", VERDICT).await;
    scene.script(
        active,
        &[
            format!("write {} x", scene.path("active").display()),
            format!("wait {}", scene.path("release").display()),
            "commit result.txt first".to_owned(),
        ],
    );
    let next = new_card(
        &mut client,
        &operator,
        "demo",
        "Backlog",
        "verdict = 'test -f second.txt'",
    )
    .await;
    scene.script(next, &["commit second.txt second".to_owned()]);
    for card in [active, next] {
        client
            .call::<method::CardMove>(&CardMoveParams {
                identity: "test".to_owned(),
                operator: operator.clone(),
                card,
                column: "Ready".to_owned(),
            })
            .await
            .unwrap();
    }
    wait_file(&scene.path("active")).await;
    let selected = json!({"identity": "test", "repo": "demo"});
    let query = json!({"identity": "test", "progress_repo": "demo"});
    let token = std::fs::read_to_string(&token_path).unwrap();
    let paused = session_rpc(addr, token.trim(), "progress.pause", selected.clone()).await;
    assert_eq!(paused["result"]["paused"], true, "{paused}");

    std::fs::write(scene.path("release"), "").unwrap();
    let show = |card| CardShowParams {
        identity: "test".to_owned(),
        card,
    };
    wait_for_done(
        &mut client,
        &show(active),
        "the active attempt to finish while paused",
    )
    .await;
    let blocker = new_card(&mut client, &operator, "demo", "Backlog", VERDICT).await;
    let witness = new_card(
        &mut client,
        &operator,
        "demo",
        "Ready",
        &format!("{VERDICT}\nblocked-by = [{blocker}]"),
    )
    .await;
    wait_for_planned_blocker(&mut client, "demo", witness, &show(next)).await;
    drop(client);
    drop(first);

    let (_second, mut client, _) = Daemon::start(&scene, &endpoint).await;
    let token = std::fs::read_to_string(&token_path).unwrap();
    let restored = read_rpc(addr, token.trim(), "status.overview", query).await;
    assert_eq!(
        restored["result"]["progress"]["queue_control"]["paused"], true,
        "{restored}"
    );
    assert_eq!(
        restored["result"]["progress"]["ready_wait"]["reason"], "manual_pause",
        "{restored}"
    );
    wait_for_planned_blocker(&mut client, "demo", witness, &show(next)).await;
    let resumed = session_rpc(addr, token.trim(), "progress.resume", selected).await;
    assert_eq!(resumed["result"]["paused"], false, "{resumed}");
    wait_for_done(
        &mut client,
        &show(next),
        "the next attempt to finish after resume",
    )
    .await;
}

#[allow(clippy::too_many_lines)]
async fn restart_with_pause(web: Option<std::net::SocketAddr>) {
    let mut scene = Scene::on_own_board().await;
    let _sibling = if let Some(addr) = web {
        let mut sibling = Scene::on_own_board().await;
        sibling.name = "sibling".to_owned();
        sibling.git(&[
            "remote",
            "set-url",
            "origin",
            "https://board-smoke.invalid/synthetic-owner/sibling.git",
        ]);
        scene.config_more = format!(
            "{}[daemon]\nweb_port = {}\n",
            sibling.repo_config_text("'docs/frozen'"),
            addr.port()
        );
        Some(sibling)
    } else {
        None
    };
    let endpoint = prepare_daemon(&mut scene).await;
    let params = |operator| PauseParams {
        identity: "test".to_owned(),
        operator,
        repo: Some("demo".to_owned()),
    };

    let (first, mut client, operator) = Daemon::start(&scene, &endpoint).await;
    client
        .call::<method::ControlPause>(&params(operator.clone()))
        .await
        .unwrap();
    let ready = new_card(&mut client, &operator, "demo", "Ready", VERDICT).await;
    scene.script(ready, &["commit result.txt done".to_owned()]);
    let blocker = new_card(&mut client, &operator, "demo", "Backlog", VERDICT).await;
    let blocked_recipe = format!("{VERDICT}\nblocked-by = [{blocker}]");
    let witness = new_card(&mut client, &operator, "demo", "Ready", &blocked_recipe).await;
    let sibling_waiting = if web.is_some() {
        let blocker = new_card(&mut client, &operator, "sibling", "Backlog", VERDICT).await;
        Some(
            new_card(
                &mut client,
                &operator,
                "sibling",
                "Ready",
                &format!("{VERDICT}\nblocked-by = [{blocker}]"),
            )
            .await,
        )
    } else {
        None
    };
    drop(client);
    drop(first); // No graceful checkpoint between the acknowledged pause and the restart.

    let (mut second, mut client, operator) = Daemon::start(&scene, &endpoint).await;
    let card = CardShowParams {
        identity: "test".to_owned(),
        card: ready,
    };
    wait_for_planned_blocker(&mut client, "demo", witness, &card).await;
    // A later board plan proves the first eligible plan finished before this assertion.
    let later = new_card(&mut client, &operator, "demo", "Ready", &blocked_recipe).await;
    wait_for_planned_blocker(&mut client, "demo", later, &card).await;
    let before = client.call::<method::CardShow>(&card).await.unwrap();
    assert_eq!(
        before.state, None,
        "the first Ready card was claimed after restart"
    );
    assert_eq!(before.row.column, "Ready");

    if let (Some(addr), Some(waiting)) = (web, sibling_waiting) {
        wait_for_planned_blocker(&mut client, "sibling", waiting, &card).await;
        #[cfg(feature = "web")]
        assert_restored_ready_wait(&scene, addr, waiting).await;
        #[cfg(not(feature = "web"))]
        let _ = addr;
    }

    client
        .call::<method::ControlResume>(&params(operator))
        .await
        .unwrap();
    wait_for_done(
        &mut client,
        &card,
        "the first Ready card to finish after resume",
    )
    .await;
    drop(client);
    std::fs::write(scene.path("stop"), "").unwrap();
    wait_for("the daemon to stop", PATIENCE, async || {
        second
            .0
            .try_wait()
            .unwrap()
            .is_some_and(|status| status.success())
    })
    .await;
}

#[cfg(feature = "web")]
async fn assert_restored_ready_wait(scene: &Scene, addr: std::net::SocketAddr, waiting: u64) {
    use serde_json::json;

    let token = std::fs::read_to_string(bosun_client::operator::web_path(
        &scene.path("operator.token"),
    ))
    .unwrap();
    let read = async |repo| {
        let reply = crate::web::tests::read_rpc(
            addr,
            token.trim(),
            "status.overview",
            json!({"identity": "test", "progress_repo": repo}),
        )
        .await;
        let progress = &reply["result"]["progress"];
        assert_eq!(progress["repo"], repo, "{reply}");
        progress["ready_wait"].clone()
    };
    let paused = read("demo").await;
    assert_eq!(paused["reason"], "manual_pause", "{paused}");
    assert!(paused["candidate"].is_null());
    wait_for(
        "the sibling's completed dependency observation",
        PATIENCE,
        async || {
            let sibling = read("sibling").await;
            sibling["reason"] == "dependencies" && sibling["dependencies"] == json!([waiting])
        },
    )
    .await;
}
