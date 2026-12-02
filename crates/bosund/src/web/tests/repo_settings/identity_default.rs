//! Scope, precedence and guarded saves through the watched settings file.

use bosun_config::{CardKeys, Place, resolve};

use super::*;
use super::{browser, fixture, observed, with_settings};

const CATALOG: &str = method::IdentityModelDefaultGet::NAME;
const PROPOSE: &str = method::IdentityModelDefaultPreview::NAME;
const CONFIRM: &str = method::IdentityModelDefaultApply::NAME;

async fn catalog(addr: SocketAddr, token: &str, identity: &str) -> Value {
    let response = browser_rpc(
        addr,
        &auth(addr, token),
        CATALOG,
        json!({"identity": identity}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

fn selection(view: &Value, label: &str) -> Value {
    json!({
        "identity": view["identity"],
        "revision": view["revision"],
        "default_preset": {"type": "set", "value": label}
    })
}

#[tokio::test]
async fn identity_model_default_keeps_repository_and_card_overrides() {
    let world = fixture().await;
    let original = fs::read_to_string(world.config_path()).unwrap();
    let explicit = original.replacen(
        "[identity.a]\n",
        "[identity.a]\ndefault_preset = 'small'\n",
        1,
    );
    for (text, expected, source) in [
        (
            &original,
            "opus",
            "`identity.a.preset.medium.model` (no preset label)",
        ),
        (&explicit, "opus", "`repo.alpha.model`"),
        (
            &explicit.replacen("model = 'opus'\n", "preset = 'rapid'\n", 1),
            "sonnet",
            "`identity.a.preset.rapid.model` (`repo.alpha.preset`)",
        ),
        (
            &explicit.replacen("model = 'opus'\n", "", 1),
            "haiku",
            "`identity.a.preset.small.model` (`identity.a.default_preset`)",
        ),
    ] {
        let config = bosun_config::parse(text, &SystemProbe::new()).unwrap();
        let repo = &config.repos["alpha"];
        let identity = &config.identities["a"];
        let place = Place {
            repo_name: "alpha",
            repo,
            identity_name: "a",
            presets: &identity.presets,
            default_preset: identity.default_preset.as_deref(),
            budget: &config.budget,
        };
        let settings = resolve(&place, &CardKeys::default());
        assert_eq!(settings.model.value.as_deref(), Some(expected));
        assert_eq!(settings.model.source.to_string(), source);
        let labelled = resolve(
            &place,
            &CardKeys {
                preset_label: Some("rapid"),
                ..CardKeys::default()
            },
        );
        assert_eq!(labelled.model.value.as_deref(), Some("sonnet"));
        let contract = resolve(
            &place,
            &CardKeys {
                preset_label: Some("rapid"),
                model: Some("card-model"),
                effort: Some("low"),
                ..CardKeys::default()
            },
        );
        assert_eq!(contract.model.value.as_deref(), Some("card-model"));
        assert_eq!(contract.effort.value.as_deref(), Some("low"));
        let unlabelled = resolve(
            &place,
            &CardKeys {
                model: Some("card-model"),
                ..CardKeys::default()
            },
        );
        assert_eq!(unlabelled.model.value.as_deref(), Some("card-model"));
        assert_eq!(unlabelled.model.source.to_string(), "the card's `model`");
        if repo.preset.is_none() && repo.model.is_none() {
            let runner = resolve(
                &place,
                &CardKeys {
                    runner: Some("codex"),
                    model: Some("card-model"),
                    ..CardKeys::default()
                },
            );
            assert_eq!(runner.provider.value, "codex");
            assert_eq!(runner.model.value.as_deref(), Some("card-model"));
            assert!(runner.preset.is_none());
        }
    }
    for label in ["private-choice", "missing"] {
        assert!(
            bosun_config::parse(
                &explicit.replace(
                    "default_preset = 'small'",
                    &format!("default_preset = '{label}'")
                ),
                &SystemProbe::new()
            )
            .is_err()
        );
    }
    crate::state::shut_down(world.state.identities).await;
}

#[tokio::test]
async fn identity_model_default_catalog_and_edits_are_scoped_and_authenticated() {
    with_settings(fixture().await, async |addr, token, path, live, reports| {
        observed(&path, &reports).await;
        let original = fs::read(&path).unwrap();
        let a = catalog(addr, token, "a").await;
        let b = catalog(addr, token, "b").await;
        assert_eq!(a["presets"], json!([
            {"preset": "medium", "provider": "claude", "model": "opus", "effort": "high"},
            {"preset": "rapid", "provider": "claude", "model": "sonnet", "effort": null},
            {"preset": "small", "provider": "claude", "model": "haiku", "effort": null},
        ]));
        assert_eq!(b["presets"], json!([
            {"preset": "private-choice", "provider": "claude", "model": "private-model", "effort": null},
        ]));
        assert_eq!(a.as_object().unwrap().len(), 9);
        assert_eq!(a["config_valid"], true);
        assert_eq!(a["fallbacks"], json!({
            "medium": [
                {"preset": "small", "provider": "claude", "model": "haiku", "effort": null},
                {"preset": "rapid", "provider": "claude", "model": "sonnet", "effort": null},
            ],
            "rapid": [],
            "small": [],
        }));
        assert_eq!(b["fallbacks"], json!({"private-choice": []}));
        assert_eq!(a["effective"], json!({
            "value": "medium", "source": "`identity.a.preset.medium` (no preset label)"
        }));
        assert_eq!(b["effective"], json!({"value": null, "source": "the default"}));
        assert!(a["configured"].is_null());
        assert!(b["configured"].is_null());
        let headers = browser(addr, token).await;
        let preview = browser_rpc(addr, &headers, PROPOSE, selection(&a, "medium")).await;
        // Explicitly choosing legacy medium changes the raw repository's resolved claim.
        assert_eq!(preview["result"]["affected_repositories"], json!(["alpha"]));
        let foreign = format!("Host: {addr}\r\nOrigin: https://example.invalid\r\nAuthorization: Bearer {token}\r\n");
        let get = call(CATALOG, json!({"identity": "a"}));
        status(&post(addr, "/rpc", &auth(addr, "bad-token"), &get).await, 401);
        status(&post(addr, "/rpc", &foreign, &get).await, 403);
        let missing = browser_rpc(addr, &headers, CATALOG, json!({"identity": "missing"})).await;
        assert_eq!(missing["error"]["code"], code::UNKNOWN_IDENTITY);
        for name in [PROPOSE, CONFIRM] {
            let valid = selection(&a, "small");
            let request = call(name, valid.clone());
            for (denied, expected) in [
                (headers.replace(token, "bad-token"), 401),
                (browser_headers(addr, token), 401),
                (headers.replace(&format!("Origin: http://{addr}\r\n"), ""), 403),
                (headers.replace(&format!("Origin: http://{addr}"), "Origin: https://example.invalid"), 403),
            ] {
                status(&post(addr, "/rpc", &denied, &request).await, expected);
            }
            for label in ["private-choice", "missing"] {
                let reply = browser_rpc(addr, &headers, name, selection(&a, label)).await;
                assert_eq!(reply["error"]["code"], code::INVALID_PARAMS, "{reply}");
            }
            let mut tampered = selection(&b, "private-choice");
            tampered["revision"] = a["revision"].clone();
            let reply = browser_rpc(addr, &headers, name, tampered).await;
            assert_eq!(reply["error"]["code"], code::REPO_SETTINGS_CHANGED, "{reply}");
            let mut extra = valid;
            extra["path"] = json!("config.toml");
            let reply = browser_rpc(addr, &headers, name, extra).await;
            assert_eq!(reply["error"]["code"], code::INVALID_PARAMS, "{reply}");
        }
        for name in [CATALOG, PROPOSE, CONFIRM] {
            let err = crate::api::dispatch(&State::empty(), name, json!({})).await.unwrap_err();
            assert_eq!(err.code, code::METHOD_NOT_FOUND);
        }
        assert_eq!(fs::read(path).unwrap(), original);
        assert!(live.borrow().identities["a"].default_preset.is_none());
        assert!(live.borrow().identities["b"].default_preset.is_none());
    }).await;
}

#[tokio::test]
async fn identity_model_default_refuses_a_stale_save_and_preview() {
    with_settings(fixture().await, async |addr, token, path, live, _| {
        let headers = browser(addr, token).await;
        let a = catalog(addr, token, "a").await;
        let mut external = fs::read_to_string(&path).unwrap();
        external.push_str("# intervening edit\n");
        fs::write(&path, &external).unwrap();
        for name in [CONFIRM, PROPOSE] {
            let reply = browser_rpc(addr, &headers, name, selection(&a, "small")).await;
            assert_eq!(
                reply["error"]["code"],
                code::REPO_SETTINGS_CHANGED,
                "{reply}"
            );
        }
        assert_eq!(fs::read_to_string(path).unwrap(), external);
        assert!(live.borrow().identities["a"].default_preset.is_none());
    })
    .await;
}

#[tokio::test]
async fn identity_model_default_previews_saves_and_reports_watcher_state() {
    let world = World::with_repos(
        FIXTURE,
        true,
        &[
            ("alpha", "a"),
            ("beta", "b"),
            ("follows", "a"),
            ("pinned", "a"),
        ],
    )
    .await;
    let path = world.config_path();
    let mut fixture: toml_edit::DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
    fixture["repo"]["follows"]
        .as_table_mut()
        .unwrap()
        .remove("model");
    let pinned = fixture["repo"]["pinned"].as_table_mut().unwrap();
    pinned.remove("model");
    pinned["preset"] = toml_edit::value("rapid");
    let initial = fixture.to_string().replace(
        "[identity.a]\n",
        "[identity.a]\ndefault_preset = 'medium'  # selection comment\n",
    );
    fs::write(&path, &initial).unwrap();
    with_settings(world, async |addr, token, path, live, reports| {
        observed(&path, &reports).await;
        let headers = browser(addr, token).await;
        let read = catalog(addr, token, "a").await;
        let request = selection(&read, "small");
        let preview = browser_rpc(addr, &headers, PROPOSE, request.clone()).await;
        assert_eq!(preview["result"]["configured"], "small", "{preview}");
        assert_eq!(preview["result"]["revision"], read["revision"]);
        assert_eq!(preview["result"]["affected_repositories"], json!(["follows"]));
        assert_eq!(preview["result"]["candidate"], json!({
            "preset": "small", "provider": "claude", "model": "haiku", "effort": null
        }));
        assert_eq!(preview["result"]["fallbacks"], json!([]));
        assert_eq!(preview["result"]["effective"], json!({
            "value": "small", "source": "`identity.a.preset.small` (`identity.a.default_preset`)"
        }));
        assert_eq!(fs::read_to_string(&path).unwrap(), initial);
        assert_eq!(live.borrow().identities["a"].default_preset.as_deref(), Some("medium"));
        let applied = browser_rpc(addr, &headers, CONFIRM, request).await;
        assert_eq!(applied["result"]["reload"]["type"], "effective", "{applied}");
        assert_eq!(applied["result"]["restart_pending"], false);
        let saved = initial.replace("default_preset = 'medium'", "default_preset = \"small\"");
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        let read = catalog(addr, token, "a").await;
        assert_eq!(read["revision"], applied["result"]["revision"]);
        assert_eq!(read["effective"], preview["result"]["effective"]);
        assert_eq!(catalog(addr, token, "b").await["effective"]["value"], Value::Null);

        // An external binding change is pending, while the default still reloads live.
        let mut changed: toml_edit::DocumentMut = saved.parse().unwrap();
        changed["identity"]["a"]["github_login"] = toml_edit::value("example");
        // Once it has its own model, this queued repository can run under legacy policy too.
        changed["repo"]["follows"]["model"] = toml_edit::value("opus");
        fs::write(&path, changed.to_string()).unwrap();
        observed(&path, &reports).await;
        let read = catalog(addr, token, "a").await;
        assert_eq!(read["restart_pending"], true);
        let result = browser_rpc(addr, &headers, CONFIRM, json!({
            "identity": "a", "revision": read["revision"], "default_preset": {"type": "inherit"}
        })).await;
        assert_eq!(result["result"]["reload"]["type"], "effective", "{result}");
        assert_eq!(result["result"]["restart_pending"], true);
        let read = catalog(addr, token, "a").await;
        assert!(read["configured"].is_null());
        assert_eq!(read["effective"]["value"], "medium");

        fs::write(&path, "[invalid").unwrap();
        observed(&path, &reports).await;
        let read = catalog(addr, token, "a").await;
        assert_eq!(read["reload"]["type"], "refused");
        assert_eq!(read["config_valid"], false);
        assert_eq!(read["effective"]["value"], "medium");
        let reply = browser_rpc(addr, &headers, CONFIRM, selection(&read, "small")).await;
        assert_eq!(reply["error"]["code"], code::REPO_SETTINGS_INVALID);
        assert_eq!(fs::read_to_string(path).unwrap(), "[invalid");
    }).await;
}
