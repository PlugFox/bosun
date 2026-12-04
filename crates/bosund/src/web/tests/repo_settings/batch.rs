//! Read-only post-batch settings over the identity-scoped web RPC.

use super::*;

const POST_BATCH: &str = "\n[repo.alpha.post_batch]\n\
    command = 'SYNTHETIC_ENV=fixture-value; echo \"<script>fixture-text</script>\" /fixture/private-path'\n\
    timeout = '7m'\n";

#[tokio::test]
async fn web_batch_settings_inspection_keeps_the_active_recipe_after_a_refused_reload() {
    let world = World::with_queue(POST_BATCH, true).await;
    with_settings(world, async |addr, token, path, _, reports| {
        let headers = auth(addr, token);
        let original = fs::read_to_string(&path).unwrap();
        observed(&path, &reports).await;
        let first = read_settings(addr, &headers).await;
        let accepted = first["post_batch"]["last_successful_reload_ms"]
            .as_i64()
            .filter(|time| *time > 0)
            .unwrap();
        assert_eq!(first["reload"]["type"], "effective");

        fs::write(&path, original.replace("'7m'", "'3h'")).unwrap();
        observed(&path, &reports).await;
        let refused = read_settings(addr, &headers).await;
        assert_eq!(refused["reload"]["type"], "refused");
        assert_eq!(
            refused["post_batch"],
            json!({
                "configured": null, "configured_timeout_s": null,
                "active": true, "active_timeout_s": "420", "last_successful_reload_ms": accepted,
            })
        );
        for private in [
            "must be at most",
            "private-path",
            "fixture-value",
            "config.toml",
        ] {
            assert!(!refused.to_string().contains(private));
        }

        fs::write(&path, original.replace(POST_BATCH, "")).unwrap();
        observed(&path, &reports).await;
        let disabled = read_settings(addr, &headers).await;
        assert_eq!(disabled["reload"]["type"], "effective");
        assert_eq!(disabled["post_batch"]["configured"], false);
        assert_eq!(disabled["post_batch"]["active"], false);
        assert!(disabled["post_batch"]["active_timeout_s"].is_null());
        assert!(
            disabled["post_batch"]["last_successful_reload_ms"]
                .as_i64()
                .unwrap()
                > accepted
        );
    })
    .await;
}

#[tokio::test]
async fn web_batch_settings_inspection_distinguishes_opt_in_and_redacts_the_recipe() {
    let world = World::with_repos(
        POST_BATCH,
        true,
        &[("alpha", "a"), ("gamma", "a"), ("beta", "b")],
    )
    .await;
    with_settings(world, async |addr, token, path, _, reports| {
        observed(&path, &reports).await;
        let headers = auth(addr, token);
        let enabled = read_settings(addr, &headers).await;
        let timestamp = &enabled["post_batch"]["last_successful_reload_ms"];
        assert!(timestamp.is_number());
        let reply = enabled.to_string();
        for private in [
            "SYNTHETIC_ENV",
            "fixture-value",
            "<script>",
            "fixture-text",
            "private-path",
            "config.toml",
        ] {
            assert!(
                !reply.contains(private),
                "post-batch settings exposed {private}"
            );
        }
        assert_eq!(
            enabled["post_batch"],
            json!({
                "configured": true, "configured_timeout_s": "420",
                "active": true, "active_timeout_s": "420", "last_successful_reload_ms": timestamp,
            })
        );

        let disabled = browser_rpc(
            addr,
            &headers,
            GET,
            json!({"identity": "a", "repo": "gamma"}),
        )
        .await;
        assert_eq!(
            disabled["result"]["post_batch"],
            json!({
                "configured": false, "configured_timeout_s": null,
                "active": false, "active_timeout_s": null, "last_successful_reload_ms": timestamp,
            })
        );
        let denied = browser_rpc(
            addr,
            &headers,
            GET,
            json!({"identity": "b", "repo": "alpha"}),
        )
        .await;
        assert_eq!(denied["error"]["code"], code::NOT_FOUND);
        assert!(denied.get("result").is_none());
        assert!(!denied.to_string().contains("fixture-text"));

        let edit = request(
            &enabled["revision"],
            json!({"post_batch": {"command": "synthetic edit"}}),
        );
        let rejected = browser_rpc(addr, &headers, PREVIEW, edit).await;
        assert_eq!(rejected["error"]["code"], code::INVALID_PARAMS);
        assert!(!rejected.to_string().contains("synthetic edit"));
    })
    .await;
}

#[tokio::test]
async fn web_batch_settings_inspection_reports_disk_changes_waiting_for_the_watcher() {
    let world = World::with_queue(POST_BATCH, true).await;
    with_settings_watcher(world, None, async |addr, token, path, _, _| {
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, original.replace("'7m'", "'2m'")).unwrap();
        let view = read_settings(addr, &auth(addr, token)).await;
        assert_eq!(view["reload"]["type"], "pending");
        assert_eq!(
            view["post_batch"],
            json!({
                "configured": true, "configured_timeout_s": "120",
                "active": true, "active_timeout_s": "420", "last_successful_reload_ms": null,
            })
        );
    })
    .await;
}
