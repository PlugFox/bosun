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

async fn new_card(client: &mut Client, operator: &str, column: &str, extra: &str) -> u64 {
    client
        .call::<method::CardNew>(&CardNewParams {
            identity: "test".to_owned(),
            operator: operator.to_owned(),
            repo: Some("demo".to_owned()),
            title: "Synthetic card".to_owned(),
            body: format!(
                "Do the synthetic work.\n\n```bosun\nverdict = 'test -f result.txt'\n{extra}\n```\n"
            ),
            labels: Vec::new(),
            column: column.to_owned(),
            issue: None,
            role: CardLinkRole::Refs,
        })
        .await
        .unwrap()
        .card
}

async fn wait_for_planned_blocker(client: &mut Client, card: u64, ready: &CardShowParams) {
    let item = format!("demo#{card}");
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
            status.repos[0]
                .waiting
                .iter()
                .any(|waiting| waiting.item == item)
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_operator_pause_survives_restart_before_the_first_eligible_claim() {
    let mut scene = Scene::on_own_board().await;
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
    let endpoint = scene_endpoint(&daemon_dir);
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
    let ready = new_card(&mut client, &operator, "Ready", "").await;
    scene.script(ready, &["commit result.txt done".to_owned()]);
    let blocker = new_card(&mut client, &operator, "Backlog", "").await;
    let blocked_by = format!("blocked-by = [{blocker}]");
    let witness = new_card(&mut client, &operator, "Ready", &blocked_by).await;
    drop(client);
    drop(first); // No graceful checkpoint between the acknowledged pause and the restart.

    let (mut second, mut client, operator) = Daemon::start(&scene, &endpoint).await;
    let card = CardShowParams {
        identity: "test".to_owned(),
        card: ready,
    };
    wait_for_planned_blocker(&mut client, witness, &card).await;
    // A later board plan proves the first eligible plan finished before this assertion.
    let later = new_card(&mut client, &operator, "Ready", &blocked_by).await;
    wait_for_planned_blocker(&mut client, later, &card).await;
    let before = client.call::<method::CardShow>(&card).await.unwrap();
    assert_eq!(
        before.state, None,
        "the first Ready card was claimed after restart"
    );
    assert_eq!(before.row.column, "Ready");

    client
        .call::<method::ControlResume>(&params(operator))
        .await
        .unwrap();
    wait_for(
        "the first Ready card to finish after resume",
        PATIENCE,
        async || {
            client
                .call::<method::CardShow>(&card)
                .await
                .unwrap()
                .row
                .column
                == "Done"
        },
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
