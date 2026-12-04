//! Repository queue commands over the dashboard's authenticated HTTP listener.

use super::write::{browser_headers, browser_rpc, sign_in};
use super::*;

#[tokio::test]
async fn web_repo_pause_resume_requires_a_session_origin_and_matching_scope() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    let control = world.state.control.clone();
    with_server(world, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = browser_headers(addr, token);
        let valid = format!("{headers}Cookie: {cookie}\r\n");
        let no_origin = format!("{}Cookie: {cookie}\r\n", auth(addr, token));
        let foreign = format!("{no_origin}Origin: https://fixture.invalid\r\n");
        let forged = cookie.split_once('=').unwrap().0;
        let wrong_cookie = format!("{headers}Cookie: {forged}=invalid\r\n");

        for name in ["progress.pause", "progress.resume"] {
            let body = call(name, json!({"identity": "a", "repo": "alpha"}));
            for (headers, expected) in [
                (&headers, 401),
                (&wrong_cookie, 401),
                (&foreign, 403),
                (&no_origin, 403),
            ] {
                status(&post(addr, "/rpc", headers, &body).await, expected);
            }
            for (params, expected) in [
                (
                    json!({"identity": "b", "repo": "alpha"}),
                    code::INVALID_PARAMS,
                ),
                (
                    json!({"identity": "forged", "repo": "alpha"}),
                    code::UNKNOWN_IDENTITY,
                ),
                (json!({"identity": "a", "repo": ""}), code::INVALID_PARAMS),
                (json!({"identity": "a", "repo": null}), code::INVALID_PARAMS),
                (
                    json!({"identity": "a", "repo": "alpha", "operator": TOKEN}),
                    code::INVALID_PARAMS,
                ),
            ] {
                let response = browser_rpc(addr, &valid, name, params).await;
                assert_eq!(response["error"]["code"], expected, "{response}");
            }
        }
        let reply = browser_rpc(addr, &valid, "progress.pause", json!({"identity":"a"})).await;
        assert_eq!(reply["error"]["code"], code::INVALID_PARAMS, "{reply}");
        for (identity, repo) in [("a", "alpha"), ("a", "gamma"), ("b", "beta")] {
            assert!(!control.manually_paused(identity, repo));
        }
    })
    .await;
}

#[tokio::test]
async fn web_repo_pause_resume_requires_a_repo_and_preserves_independent_holds() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    let control = world.state.control.clone();
    let writer = world.state.identities["a"].store.writer();
    control
        .persist_pause(writer, "a", Some("gamma"), true)
        .await
        .unwrap();
    control
        .persist_pause(writer, "a", None, true)
        .await
        .unwrap();
    with_server(world, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let selected = json!({"identity": "a", "repo": "alpha"});
        let reply = browser_rpc(addr, &headers, "progress.resume", json!({"identity":"a"})).await;
        assert_eq!(reply["error"]["code"], code::INVALID_PARAMS, "{reply}");
        assert!(control.manually_paused("a", "alpha"), "the identity remains paused");

        let paused = browser_rpc(addr, &headers, "progress.pause", selected.clone()).await;
        assert_eq!(paused["result"], json!({
            "identity": "a", "repo": "alpha", "paused": true, "identity_paused": true, "hold": "pause",
        }));
        let conflict = browser_rpc(addr, &headers, "progress.pause", selected.clone()).await;
        assert_eq!(conflict["error"]["code"], code::CONFLICT, "{conflict}");
        let resumed = browser_rpc(addr, &headers, "progress.resume", selected.clone()).await;
        assert_eq!(resumed["result"], json!({
            "identity": "a", "repo": "alpha", "paused": false, "identity_paused": true, "hold": "pause",
        }));
        control.resume("a", None, 0);

        control.set_daily("a", Some(i64::MAX));
        let paused = browser_rpc(addr, &headers, "progress.pause", selected.clone()).await;
        assert_eq!(paused["result"]["paused"], true);
        let resumed = browser_rpc(addr, &headers, "progress.resume", selected.clone()).await;
        assert_eq!(resumed["result"], json!({
            "identity": "a", "repo": "alpha", "paused": false, "identity_paused": false, "hold": "daily_cap",
        }));
        let progress = read_rpc(addr, token, "status.overview", json!({
            "identity": "a", "progress_repo": "alpha",
        })).await;
        assert_eq!(progress["result"]["progress"]["queue_control"], resumed["result"]);
        assert_eq!(progress["result"]["progress"]["ready_wait"]["reason"], "hold");

        control.set_daily("a", None);
        control.set_auto("alpha", Some(i64::MAX));
        let paused = browser_rpc(addr, &headers, "progress.pause", selected.clone()).await;
        assert_eq!(paused["result"]["paused"], true);
        let resumed = browser_rpc(addr, &headers, "progress.resume", selected).await;
        assert_eq!(resumed["result"]["hold"], "interactive_pause");
        assert!(!control.manually_paused("a", "alpha"));
        assert!(control.manually_paused("a", "gamma"));
        assert!(!control.manually_paused("b", "beta"));
    })
    .await;
}
