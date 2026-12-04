//! Repository settings over the real HTTP admission and config watcher, with synthetic files.

mod batch;
mod identity_default;

use std::fs;
use std::path::{Path, PathBuf};

use tokio::sync::watch;

use super::write::{browser_headers, browser_rpc, sign_in};
use super::*;
use crate::config_watch::{self, Baseline, Reported};

const GET: &str = method::RepoSettingsGet::NAME;
const PREVIEW: &str = method::RepoSettingsPreview::NAME;
const APPLY: &str = method::RepoSettingsApply::NAME;
const FIXTURE: &str = "
# This comment belongs to the identity fixtures.
[identity.a.preset.medium]
provider = 'claude'
model = 'opus'
effort = 'high'
fallback = ['small', 'rapid']

[identity.a.preset.small]
provider = 'claude'
model = 'haiku'

[identity.a.preset.rapid]
provider = 'claude'
model = 'sonnet'

[identity.b.preset.private-choice]
provider = 'claude'
model = 'private-model'

[budget]
item_eqv = 4_000_000
item_wall_clock = '30m'

[daemon]
web_token = 'bosun-web-synthetic-fixture-token-375'

[repo.alpha.verdict]
shell = 'fixture-private-shell'  # preserve this line and spacing
timeout = '2m'  # keep this timeout comment
";

async fn fixture() -> World {
    World::with_queue(FIXTURE, true).await
}

async fn with_settings(
    world: World,
    test: impl AsyncFnOnce(SocketAddr, &str, PathBuf, watch::Receiver<Arc<Config>>, Reported),
) {
    with_settings_watcher(world, Some(Duration::from_millis(20)), test).await;
}

async fn with_settings_watcher(
    world: World,
    interval: Option<Duration>,
    test: impl AsyncFnOnce(SocketAddr, &str, PathBuf, watch::Receiver<Arc<Config>>, Reported),
) {
    let path = world.config_path();
    let start = world.config();
    let baseline = Baseline::new(start.clone());
    let (tx, rx) = watch::channel(Arc::new(start));
    let reported = Reported::default();
    let probe = Arc::new(SystemProbe::new());
    let file = SettingsFile::new(
        path.clone(),
        rx.clone(),
        reported.clone(),
        baseline.clone(),
        probe.clone(),
        TOKEN,
    );
    let watcher = interval.map(|every| {
        config_watch::spawn(path.clone(), tx, probe, every, reported.clone(), baseline)
    });
    with_server_parts(world, None, Some(file), async |addr, token| {
        test(addr, token, path, rx, reported).await;
        if let Some(watcher) = watcher {
            watcher.abort();
            let _ = watcher.await;
        }
    })
    .await;
}

fn target() -> Value {
    json!({"identity": "a", "repo": "alpha"})
}

#[tokio::test]
async fn ready_admission_preview_rejects_a_settings_edit_on_disk() {
    let world = World::with_queue("", true).await;
    let card = world
        .ok(
            "card.new",
            json!({
                "identity": "a", "repo": "alpha", "operator": TOKEN, "title": "Draft",
                "body": "Synthetic task.\n\n```bosun\nverdict = 'true'\n```",
            }),
        )
        .await["card"]
        .clone();
    with_settings(world, async |addr, token, path, _, _| {
        let browser = browser_headers(addr, token);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{browser}Cookie: {cookie}\r\n");
        let card_params = json!({"identity": "a", "card": card});
        let before = browser_rpc(addr, &browser, "card.show", card_params.clone()).await;
        let params = json!({
            "identity": "a", "card": card, "source": "Backlog",
            "source_guard": before["result"]["placement_guard"], "target": {"type": "top"},
        });
        let preview = browser_rpc(addr, &browser, "card.ready_preview", params.clone()).await;
        assert!(preview["result"]["guard"].is_string(), "{preview}");

        let config = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{config}\n[budget]\nitem_eqv = 500_000\n")).unwrap();
        let mut place = params;
        place["column"] = json!("Ready");
        place["ready_preview_guard"] = preview["result"]["guard"].clone();
        let error = browser_rpc(addr, &headers, "card.place", place).await;
        assert_eq!(error["error"]["code"], code::CONFLICT, "{error}");
        let after = browser_rpc(addr, &browser, "card.show", card_params).await;
        assert_eq!(after["result"], before["result"]);
    })
    .await;
}

async fn read_settings(addr: SocketAddr, headers: &str) -> Value {
    let reply = browser_rpc(addr, headers, GET, target()).await;
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}

fn request(revision: &Value, edits: Value) -> Value {
    let mut params = target();
    params["revision"] = revision.clone();
    params["edits"] = edits;
    params
}

async fn browser(addr: SocketAddr, token: &str) -> String {
    format!(
        "{}Cookie: {}\r\n",
        browser_headers(addr, token),
        sign_in(addr, token).await
    )
}

async fn observed(path: &Path, reports: &Reported) {
    let stamp = digest(&fs::read(path).unwrap());
    tokio::time::timeout(
        Duration::from_secs(3),
        reports.subscribe().wait_for(|seen| {
            seen.observation
                .is_some_and(|observation| observation.digest == stamp)
        }),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn repo_settings_returns_only_allowlisted_fields_and_presets() {
    let world = fixture().await;
    world.state.identities["b"]
        .store
        .writer()
        .write(vec![bosun_store::Write::ChannelAdded(
            bosun_store::NewChannel {
                name: "private-channel".into(),
                kind: "webhook".into(),
                params: [("url".into(), "https://example.invalid/private-hook".into())].into(),
                events: vec!["item_done".into()],
                min_gap_ms: 0,
                secret_entry: "private-credential-entry".into(),
                at_ms: 0,
            },
        )])
        .await
        .unwrap();
    with_settings(world, async |addr, token, path, _, reports| {
        observed(&path, &reports).await;
        let headers = auth(addr, token);
        let read = read_settings(addr, &headers).await;
        let keys: Vec<_> = read
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "configured",
                "effective",
                "identity",
                "identity_default",
                "landing",
                "notification_channels_configured",
                "post_batch",
                "presets",
                "reload",
                "repo",
                "restart_pending",
                "revision",
                "worktree_enabled"
            ]
        );
        let text = read.to_string();
        for private in [
            "private-",
            "beta",
            "config.toml",
            "database",
            "claude_config_dir",
            token,
            TOKEN,
        ] {
            assert!(
                !text.contains(private),
                "a private field appeared in the view"
            );
        }
        assert_eq!(read["reload"]["type"], "effective");
        assert_eq!(read["configured"]["model"], "opus");
        assert!(read["configured"]["preset"].is_null());
        assert_eq!(read["effective"]["preset"]["value"], "medium");
        assert_eq!(read["effective"]["fallback"]["value"][0]["preset"], "small");
        assert_eq!(read["effective"]["fallback"]["value"][1]["preset"], "rapid");
        assert!(
            read["effective"]["fallback"]["source"]
                .as_str()
                .unwrap()
                .contains("identity.a.preset.medium.fallback")
        );
        assert_eq!(read["landing"]["type"], "local");
        assert_eq!(read["worktree_enabled"], false);
        assert_eq!(read["notification_channels_configured"], false);
        let other = browser_rpc(
            addr,
            &headers,
            GET,
            json!({"identity": "b", "repo": "beta"}),
        )
        .await;
        assert_eq!(other["result"]["presets"][0]["preset"], "private-choice");
        assert_eq!(other["result"]["notification_channels_configured"], true);
        for private in [
            "private-channel",
            "private-credential-entry",
            "private-hook",
        ] {
            assert!(!other.to_string().contains(private));
        }
    })
    .await;
}

#[tokio::test]
async fn repo_settings_refuses_a_repo_outside_the_named_identity() {
    with_settings(fixture().await, async |addr, token, path, live, _| {
        let original = fs::read(&path).unwrap();
        let headers = browser(addr, token).await;
        let view = read_settings(addr, &headers).await;
        for (identity, repo) in [("b", "alpha"), ("a", "beta"), ("a", "missing"), ("a", "../config.toml")] {
            let reply = browser_rpc(addr, &headers, GET, json!({"identity": identity, "repo": repo})).await;
            assert_eq!(reply["error"]["code"], code::NOT_FOUND);
            for name in [PREVIEW, APPLY] {
                let reply = browser_rpc(addr, &headers, name, json!({"identity": identity, "repo": repo,
                    "revision": view["revision"], "edits": {"priority": {"type": "set", "value": 90}}})).await;
                assert_eq!(reply["error"]["code"], code::NOT_FOUND);
            }
        }
        let reply = browser_rpc(addr, &headers, GET, json!({"identity": "missing", "repo": "alpha"})).await;
        assert_eq!(reply["error"]["code"], code::UNKNOWN_IDENTITY);
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(live.borrow().repos["alpha"].priority, 0);
    }).await;
}

#[tokio::test]
async fn repo_settings_conflicts_when_the_revision_is_stale() {
    with_settings(fixture().await, async |addr, token, path, live, _| {
        let headers = browser(addr, token).await;
        let view = read_settings(addr, &headers).await;
        let mut external = fs::read_to_string(&path).unwrap();
        external.push_str("# intervening write by the operator\n");
        fs::write(&path, &external).unwrap();
        let edit = request(
            &view["revision"],
            json!({"priority": {"type": "set", "value": 90}}),
        );
        let reply = browser_rpc(addr, &headers, APPLY, edit.clone()).await;
        assert_eq!(reply["error"]["code"], code::REPO_SETTINGS_CHANGED);
        let reply = browser_rpc(addr, &headers, PREVIEW, edit).await;
        assert_eq!(reply["error"]["code"], code::REPO_SETTINGS_CHANGED);
        assert_eq!(fs::read_to_string(path).unwrap(), external);
        assert_eq!(live.borrow().repos["alpha"].priority, 0);
    })
    .await;
}

#[tokio::test]
async fn repo_settings_validates_previews_and_persists_only_confirmed_fields() {
    with_settings(fixture().await, async |addr, token, path, live, _| {
        let original = fs::read_to_string(&path).unwrap();
        let headers = browser(addr, token).await;
        let view = read_settings(addr, &headers).await;
        let params = request(&view["revision"], json!({
            "preset": {"type": "set", "value": "medium"},
            "model": {"type": "set", "value": "sonnet"},
            "effort": {"type": "set", "value": "low"},
            "fallback": {"type": "set", "value": ["rapid", "small"]},
            "priority": {"type": "set", "value": 17},
            "budget_eqv": {"type": "set", "value": "2000000"},
            "budget_wall_s": {"type": "set", "value": "480"},
            "verdict_timeout_s": {"type": "set", "value": "63"},
            "auto_pause": {"type": "set", "value": false},
        }));
        let preview = browser_rpc(addr, &auth(addr, token), PREVIEW, params.clone()).await;
        let proposed = &preview["result"];
        assert_eq!(proposed["configured"]["model"], "sonnet", "{preview}");
        assert_eq!(proposed["effective"]["model"]["value"], "opus");
        assert_eq!(proposed["effective"]["effort"]["value"], "high");
        assert_eq!(proposed["effective"]["fallback"]["value"][0]["preset"], "rapid");
        assert_eq!(proposed["effective"]["fallback"]["value"][0]["effort"], "low");
        assert_eq!(proposed["effective"]["fallback"]["source"], "`repo.alpha.fallback`");
        assert_eq!(proposed["effective"]["budget_eqv"]["source"], "`repo.alpha.budget.eqv`");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(live.borrow().repos["alpha"].priority, 0);
        let applied = browser_rpc(addr, &headers, APPLY, params).await;
        assert_eq!(applied["result"]["reload"]["type"], "effective", "{applied}");
        assert_eq!(applied["result"]["restart_pending"], false);
        let after = read_settings(addr, &headers).await;
        assert_eq!(after["revision"], applied["result"]["revision"]);
        assert_eq!(after["configured"], proposed["configured"]);
        assert_eq!(after["effective"], proposed["effective"]);
        let expected = original.replace("model = 'opus'\n\n[repo.beta]", concat!(
            "model = \"sonnet\"\npreset = \"medium\"\neffort = \"low\"\nfallback = [\"rapid\", \"small\"]\npriority = 17\nauto_pause = false\n",
            "budget = { eqv = \"2000000\", wall = \"480s\" }\n\n[repo.beta]",
        )).replace("timeout = '2m'", "timeout = \"63s\"");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);

        let inherit = request(&after["revision"], json!({
            "fallback": {"type": "inherit"},
            "budget_eqv": {"type": "inherit"},
            "verdict_timeout_s": {"type": "inherit"},
            "priority": {"type": "inherit"},
        }));
        let applied = browser_rpc(addr, &headers, APPLY, inherit).await;
        assert_eq!(applied["result"]["reload"]["type"], "effective", "{applied}");
        let after = read_settings(addr, &headers).await;
        assert_eq!(after["configured"]["budget_wall_s"], "480");
        assert_eq!(after["effective"]["fallback"]["value"][0]["preset"], "small");
        assert_eq!(after["effective"]["priority"]["source"], "the default");
        assert_eq!(after["effective"]["budget_eqv"]["value"], "4000000");
        assert_eq!(after["effective"]["verdict_timeout_s"]["value"], "1800");
        assert!(after["configured"]["verdict_timeout_s"].is_null());
    }).await;
}

#[tokio::test]
async fn repo_settings_rejects_unsupported_values_and_unadmitted_writes() {
    with_settings(fixture().await, async |addr, token, path, live, _| {
        let original = fs::read(&path).unwrap();
        let headers = browser(addr, token).await;
        let view = read_settings(addr, &headers).await;
        for edits in [
            json!({"preset": {"type": "set", "value": "private-choice"}}),
            json!({"effort": {"type": "set", "value": "fast"}}),
            json!({"fallback": {"type": "set", "value": ["small", "small"]}}),
            json!({"model": {"type": "set", "value": "../path"}}),
            json!({"priority": {"type": "set", "value": -1}}),
            json!({"priority": {"type": "inherit", "value": 4}}),
            json!({"budget_eqv": {"type": "set", "value": 4}}),
            json!({"verdict_timeout_s": {"type": "set", "value": "0"}}),
            json!({"auto_pause": {"type": "set", "value": "false"}}),
            json!({"worktree": {"type": "inherit"}}),
            json!({"shell": {"type": "set", "value": "fixture-command"}}),
        ] {
            let params = request(&view["revision"], edits);
            for name in [PREVIEW, APPLY] {
                let reply = browser_rpc(addr, &headers, name, params.clone()).await;
                assert_eq!(
                    reply["error"]["code"],
                    code::INVALID_PARAMS,
                    "{params}: {reply}"
                );
                assert_eq!(reply["error"]["message"], "Invalid params");
            }
        }
        let params = request(
            &view["revision"],
            json!({"priority": {"type": "set", "value": 90}}),
        );
        let body = call(APPLY, params.clone());
        for (headers, expected) in [
            (headers.replace(token, "bad-token"), 401),
            (browser_headers(addr, token), 401),
            (
                headers.replace(&format!("Origin: http://{addr}\r\n"), ""),
                403,
            ),
            (
                headers.replace(
                    &format!("Origin: http://{addr}"),
                    "Origin: https://example.invalid",
                ),
                403,
            ),
        ] {
            status(&post(addr, "/rpc", &headers, &body).await, expected);
        }
        for name in [GET, PREVIEW, APPLY] {
            let err = crate::api::dispatch(&State::empty(), name, params.clone())
                .await
                .unwrap_err();
            assert_eq!(err.code, code::METHOD_NOT_FOUND);
        }
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(live.borrow().repos["alpha"].priority, 0);
    })
    .await;
}

#[tokio::test]
async fn repo_settings_serializes_concurrent_edits() {
    with_settings(fixture().await, async |addr, token, _, live, _| {
        let headers = browser(addr, token).await;
        let view = read_settings(addr, &headers).await;
        let params = |value| {
            request(
                &view["revision"],
                json!({"priority": {"type": "set", "value": value}}),
            )
        };
        let (a, b) = tokio::join!(
            browser_rpc(addr, &headers, APPLY, params(41)),
            browser_rpc(addr, &headers, APPLY, params(82)),
        );
        let (winner, loser, priority) = if a.get("result").is_some() {
            (a, b, 41)
        } else {
            (b, a, 82)
        };
        assert_eq!(winner["result"]["reload"]["type"], "effective", "{winner}");
        assert_eq!(loser["error"]["code"], code::REPO_SETTINGS_CHANGED);
        assert_eq!(live.borrow().repos["alpha"].priority, priority);
        assert_eq!(
            read_settings(addr, &headers).await["configured"]["priority"],
            priority
        );
    })
    .await;
}

#[tokio::test]
async fn repo_settings_reports_refused_reload_and_restart_pending() {
    with_settings(fixture().await, async |addr, token, path, live, reports| {
        let headers = browser(addr, token).await;
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, "[secret-broken-config").unwrap();
        observed(&path, &reports).await;
        let view = read_settings(addr, &headers).await;
        assert_eq!(view["reload"]["type"], "refused");
        assert!(view["configured"].is_null());
        assert_eq!(view["effective"]["model"]["value"], "opus");
        let params = request(
            &view["revision"],
            json!({"priority": {"type": "set", "value": 90}}),
        );
        let reply = browser_rpc(addr, &headers, APPLY, params).await;
        assert_eq!(reply["error"]["code"], code::REPO_SETTINGS_INVALID);
        assert_eq!(fs::read_to_string(&path).unwrap(), "[secret-broken-config");
        assert_eq!(live.borrow().repos["alpha"].priority, 0);

        let binding_change = original.replace(
            "[identity.a]\n",
            "[identity.a]\ngithub_login = 'fixture-login'\n",
        );
        fs::write(&path, binding_change).unwrap();
        observed(&path, &reports).await;
        let view = read_settings(addr, &headers).await;
        assert_eq!(view["reload"]["type"], "effective");
        assert_eq!(view["restart_pending"], true);
        assert!(!view.to_string().contains("fixture-login"));
        let params = request(
            &view["revision"],
            json!({"priority": {"type": "set", "value": 90}}),
        );
        let reply = browser_rpc(addr, &headers, APPLY, params).await;
        assert_eq!(reply["result"]["reload"]["type"], "effective");
        assert_eq!(reply["result"]["restart_pending"], true);
        assert_eq!(live.borrow().repos["alpha"].priority, 90);
        let other = browser_rpc(
            addr,
            &headers,
            GET,
            json!({"identity": "b", "repo": "beta"}),
        )
        .await;
        assert_eq!(other["result"]["restart_pending"], false);
    })
    .await;
}
