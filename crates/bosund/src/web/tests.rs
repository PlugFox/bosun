//! HTTP requests to temporary loopback listeners backed by synthetic stores.

mod attempt_timeline;
mod cleanup;
mod notifications;
mod progress;
mod queue_control;
mod reflect;
mod repo_settings;
mod write;

use bosun_config::SystemProbe;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::oneshot;

use super::*;
use crate::view_tests::{TOKEN, World};

async fn with_server(world: World, test: impl AsyncFnOnce(SocketAddr, &str)) {
    with_server_assets(world, None, test).await;
}

async fn with_server_assets(
    world: World,
    assets: Option<Bundle>,
    test: impl AsyncFnOnce(SocketAddr, &str),
) {
    with_server_parts(world, assets, None, test).await;
}

async fn with_server_parts(
    world: World,
    assets: Option<Bundle>,
    settings: Option<SettingsFile>,
    test: impl AsyncFnOnce(SocketAddr, &str),
) {
    let config = world.config();
    let state = Arc::new(world.state);
    with_server_state(&state, config, assets, settings, test).await;
    crate::state::shut_down(Arc::try_unwrap(state).unwrap().identities).await;
}

pub(crate) async fn with_rpc_server(
    state: &Arc<State>,
    config: Config,
    test: impl AsyncFnOnce(SocketAddr, &str),
) {
    with_server_state(state, config, None, None, test).await;
}

async fn with_server_state(
    state: &Arc<State>,
    mut config: Config,
    assets: Option<Bundle>,
    settings: Option<SettingsFile>,
    test: impl AsyncFnOnce(SocketAddr, &str),
) {
    let dir = tempfile::tempdir().unwrap();
    config.daemon.web_port = Some(0);
    let mut server = Server::configured(&config, &dir.path().join("operator.token"))
        .await
        .unwrap()
        .unwrap();
    if let Some(assets) = assets {
        Arc::get_mut(&mut server.access).unwrap().assets = assets;
    }
    if let Some(settings) = settings {
        server.attach_repo_settings(settings);
    }
    let addr = server.addr;
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(addr.port(), 0);
    let path = server.token.path.clone();
    let file = std::fs::read_to_string(&path).unwrap();
    let token = file.trim();
    assert!(token.starts_with("bosun-web-"));
    let (stop, stopped) = oneshot::channel();
    tokio::join!(
        server.serve(state, TOKEN.to_owned(), async { stopped.await.unwrap() }),
        async {
            test(addr, token).await;
            stop.send(()).unwrap();
        }
    );
    assert!(!path.exists());
}

async fn exchange(addr: SocketAddr, request: String) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        reply
    })
    .await
    .expect("the HTTP exchange timed out")
}

fn call(method: &str, params: Value) -> String {
    serde_json::to_string(&bosun_api::rpc::Request {
        jsonrpc: bosun_api::rpc::JSONRPC.to_owned(),
        id: Some(json!(7)),
        method: method.to_owned(),
        params,
    })
    .unwrap()
}

async fn post(addr: SocketAddr, target: &str, headers: &str, body: &str) -> String {
    exchange(addr, format!(
        "POST {target} HTTP/1.1\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )).await
}

async fn get(addr: SocketAddr, headers: &str) -> String {
    get_path(addr, "/", headers).await
}

async fn get_path(addr: SocketAddr, path: &str, headers: &str) -> String {
    exchange(addr, format!("GET {path} HTTP/1.1\r\n{headers}\r\n")).await
}

fn auth(addr: SocketAddr, token: &str) -> String {
    format!("Host: {addr}\r\nAuthorization: Bearer {token}\r\n")
}

fn status(reply: &str, code: u16) {
    let line = reply.lines().next().unwrap_or_default();
    assert!(line.starts_with(&format!("HTTP/1.1 {code} ")), "{line}");
}

fn rpc_response(reply: &str) -> Value {
    status(reply, 200);
    let value: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], 7);
    value
}

pub(crate) async fn read_rpc(addr: SocketAddr, token: &str, method: &str, params: Value) -> Value {
    rpc_response(&post(addr, "/rpc", &auth(addr, token), &call(method, params)).await)
}

pub(crate) async fn session_rpc(
    addr: SocketAddr,
    token: &str,
    method: &str,
    params: Value,
) -> Value {
    let cookie = write::sign_in(addr, token).await;
    let headers = format!(
        "{}Cookie: {cookie}\r\n",
        write::browser_headers(addr, token)
    );
    write::browser_rpc(addr, &headers, method, params).await
}

#[tokio::test]
async fn web_http_refuses_wrong_host() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let hello = call("hello", Value::Null);
        let host = format!(
            "Host: localhost:{}\r\nAuthorization: Bearer {token}\r\n",
            addr.port()
        );
        status(&post(addr, "/rpc", &host, &hello).await, 403);
        for headers in [
            String::new(),
            format!("Host: {addr}\r\nHost: {addr}\r\n"),
            format!("Host: {addr}, {addr}\r\n"),
        ] {
            status(&get(addr, &headers).await, 403);
        }
    })
    .await;
}

#[tokio::test]
async fn web_http_refuses_bad_credentials() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let hello = call("hello", Value::Null);
        for headers in [
            format!("Host: {addr}\r\n"),
            auth(addr, "incorrect"),
            auth(addr, TOKEN),
            format!("Host: {addr}\r\nAuthorization: Basic {token}\r\n"),
            format!("{}Authorization: Bearer {token}\r\n", auth(addr, token)),
        ] {
            status(&post(addr, "/rpc", &headers, &hello).await, 401);
        }
    })
    .await;
}

#[tokio::test]
async fn telegram_follow_health_web_requires_authentication_and_scopes_identity() {
    let world = World::with_queue(
        "[daemon.telegram_bot]\nidentity = 'a'\nchannel = 'missing'\nallowed_user_ids = '101'\n",
        true,
    )
    .await;
    let config = world.config().daemon.telegram_bot.unwrap();
    assert!(
        crate::telegram_bot::start(&world.state, Some(&config))
            .await
            .is_none()
    );
    with_server(world, async |addr, token| {
        let method = method::NotifyTelegramHealth::NAME;
        let a = call(method, json!({"identity": "a"}));
        let b = call(method, json!({"identity": "b"}));
        status(
            &post(addr, "/rpc", &format!("Host: {addr}\r\n"), &a).await,
            401,
        );
        let headers = auth(addr, token);
        let read = async |body: &str| {
            let reply = post(addr, "/rpc", &headers, body).await;
            serde_json::from_value::<bosun_api::TelegramHealth>(
                rpc_response(&reply)["result"].clone(),
            )
            .unwrap()
        };
        assert_eq!(
            read(&a).await.state,
            bosun_api::TelegramWorkerState::Unavailable
        );
        assert_eq!(
            read(&b).await.state,
            bosun_api::TelegramWorkerState::Disabled
        );
        assert_eq!(read(&b).await.last_error, None);
    })
    .await;
}

#[tokio::test]
async fn notification_outbox_web_requires_authentication_and_returns_only_scoped_status() {
    use std::collections::BTreeMap;

    use bosun_store::{NewNotice, Write};

    let world = World::with_queue("", true).await;
    let served = &world.state.identities["a"];
    served.notify.stop().await;
    world
        .ok(
            method::NotifyChannelAdd::NAME,
            json!({
                "operator": TOKEN, "identity": "a", "name": "fixture-hook", "kind": "webhook",
                "params": {"url": "https://example.invalid/hook/private-fixture"},
                "secret": "synthetic-signing-key", "events": ["needs_you"], "min_gap_s": 5
            }),
        )
        .await;
    let now = crate::overview::now_ms();
    let retry = now + 120_000;
    let writer = served.store.writer();
    writer
        .write(vec![Write::NoticeQueued(NewNotice {
            key: "private-fixture-notice".to_owned(),
            event: "needs_you".to_owned(),
            repo: "alpha".to_owned(),
            item: None,
            facts: BTreeMap::new(),
            at_ms: now,
        })])
        .await
        .unwrap();
    let pending = served
        .store
        .reader()
        .pending_notices("fixture-hook")
        .await
        .unwrap();
    writer
        .write(vec![Write::NoticesFailed {
            ids: vec![pending[0].id],
            error: "POST https://example.invalid/hook/private-fixture: 429 private error"
                .to_owned(),
            at_ms: now,
            retry_at_ms: retry,
        }])
        .await
        .unwrap();

    with_server(world, async |addr, token| {
        let method = method::NotifyChannelStatus::NAME;
        let request = call(method, json!({"identity": "a"}));
        for headers in [format!("Host: {addr}\r\n"), auth(addr, TOKEN)] {
            status(&post(addr, "/rpc", &headers, &request).await, 401);
        }
        let headers = auth(addr, token);
        let foreign = format!("{headers}Origin: https://example.invalid\r\n");
        status(&post(addr, "/rpc", &foreign, &request).await, 403);
        let read = async |body: &str| rpc_response(&post(addr, "/rpc", &headers, body).await);

        let a = read(&request).await;
        let age = a["result"]["channels"][0]["oldest_pending_age_ms"]
            .as_i64()
            .unwrap();
        assert!(age >= 0);
        assert_eq!(
            a["result"],
            json!({"identity": "a", "channels": [{
                "name": "fixture-hook", "kind": "webhook", "secret_present": true,
                "pending": 1, "sent": 0, "dropped": 0, "oldest_pending_age_ms": age,
                "next_retry_at_ms": retry, "last_failure": "rate_limited"
            }]}),
        );
        assert_eq!(
            read(&call(method, json!({"identity": "b"}))).await["result"],
            json!({"identity": "b", "channels": []})
        );
        assert_eq!(
            read(&call(method, json!({"identity": "unserved"}))).await["error"]["code"],
            code::UNKNOWN_IDENTITY
        );

        for restricted in [
            method::NotifyChannelList::NAME,
            method::NotifyChannelAdd::NAME,
            method::NotifyChannelRemove::NAME,
            method::NotifyChannelTest::NAME,
        ] {
            let response = read(&call(
                restricted,
                json!({"identity": "a", "name": "fixture-hook"}),
            ))
            .await;
            assert_eq!(
                response["error"]["code"],
                code::METHOD_NOT_FOUND,
                "{restricted}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn web_http_refuses_non_board_methods() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let headers = auth(addr, token);
        for (method, params) in [
            ("control.status", json!({"identity": "a"})),
            (
                "session.get",
                json!({"identity": "a", "session": "synthetic"}),
            ),
            ("events.subscribe", json!({"identity": "a"})),
        ] {
            let response = post(addr, "/rpc", &headers, &call(method, params)).await;
            assert_eq!(
                rpc_response(&response)["error"]["code"],
                code::METHOD_NOT_FOUND,
                "{method}"
            );
        }
        let listed = post(
            addr,
            "/rpc",
            &headers,
            &call("card.list", json!({"identity": "a"})),
        )
        .await;
        assert_eq!(rpc_response(&listed)["result"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn board_page_is_available_to_the_web_reader() {
    let world = World::with_queue("", true).await;
    world
        .ok(
            "card.new",
            json!({
                "identity": "a", "operator": TOKEN, "repo": "alpha",
                "title": "Synthetic", "body": "Synthetic body"
            }),
        )
        .await;
    with_server(world, async |addr, token| {
        let read = call("card.page", json!({"identity": "a", "column": "Backlog"}));
        let reply = rpc_response(&post(addr, "/rpc", &auth(addr, token), &read).await);
        assert_eq!(reply["result"]["total"], 1);
        let row = &reply["result"]["rows"][0];
        assert_eq!(row["title"], "Synthetic");
        assert_eq!(row["completed_ms"], Value::Null);
        assert!(row.get("body").is_none());
        assert!(row.get("journal").is_none());
        status(
            &post(addr, "/rpc", &auth(addr, "other-token"), &read).await,
            401,
        );
    })
    .await;
}

#[tokio::test]
async fn web_usage_reads_are_allowlisted() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let headers = format!("{}Origin: http://{addr}\r\n", auth(addr, token));
        for name in ["tokens.by_repo", "control.pause", "tokens.unknown"] {
            let response = post(
                addr,
                "/rpc",
                &headers,
                &call(name, json!({"identity": "a"})),
            )
            .await;
            assert_eq!(
                rpc_response(&response)["error"]["code"],
                code::METHOD_NOT_FOUND,
                "{name}"
            );
        }
        for (name, identity_path) in [
            ("tokens.by_model", "/summary/identity"),
            ("tokens.pace", "/identity"),
            ("status.overview", "/identity"),
        ] {
            let request = call(name, json!({"identity": "a"}));
            let response = post(addr, "/rpc", &headers, &request).await;
            let result = &rpc_response(&response)["result"];
            assert_eq!(result.pointer(identity_path), Some(&json!("a")), "{name}");
            if name == "status.overview" {
                assert_eq!(result["paused"], false);
            }

            let foreign = format!("{}Origin: http://foreign.invalid\r\n", auth(addr, token));
            for (headers, expected) in [
                (format!("Host: {addr}\r\n"), 401),
                (auth(addr, TOKEN), 401),
                (auth(addr, "foreign-web-token"), 401),
                (foreign, 403),
            ] {
                status(&post(addr, "/rpc", &headers, &request).await, expected);
            }
            for (params, expected) in [
                (json!({"identity": "unserved"}), code::UNKNOWN_IDENTITY),
                (json!({"identity": ["a", "b"]}), code::INVALID_PARAMS),
                (json!({}), code::INVALID_PARAMS),
            ] {
                let response = post(addr, "/rpc", &headers, &call(name, params)).await;
                assert_eq!(rpc_response(&response)["error"]["code"], expected, "{name}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn web_usage_matches_the_cli_range_and_separates_providers_and_identities() {
    use crate::view_tests::message;

    let world = World::with_queue("", true).await;
    let from = crate::overview::now_ms() - 60_000;
    let to = from + 30_000;
    let mut writes = message(1, "window", from, 120, 60);
    // The same model name can occur under different providers.
    let mut codex = message(2, "window", to - 1, 300, 0);
    for write in &mut codex {
        match write {
            bosun_store::Write::SourceFile(file) => "codex".clone_into(&mut file.provider),
            bosun_store::Write::Message { message, .. } => {
                "codex".clone_into(&mut message.provider);
                message.usage.tokens.output = 15;
                message.usage.tokens.cache_write_5m = 20;
                message.usage.tokens.cache_write_1h = 25;
            }
            _ => unreachable!("the fixture is one source file and one message"),
        }
    }
    writes.extend(codex);
    writes.extend(message(3, "window", from - 1, 7_000, 0));
    writes.extend(message(4, "window", to, 8_000, 0));
    world.state.identities["a"]
        .store
        .writer()
        .write(writes)
        .await
        .unwrap();
    world.state.identities["b"]
        .store
        .writer()
        .write(message(5, "window", from, 9_000, 0))
        .await
        .unwrap();

    let params = json!({"identity": "a", "from_ms": from, "to_ms": to});
    let cli = api::dispatch(&world.state, method::TokensByModel::NAME, params.clone())
        .await
        .unwrap();
    let by_session = api::dispatch(&world.state, method::TokensBySession::NAME, params.clone())
        .await
        .unwrap();
    with_server(world, async move |addr, token| {
        let headers = auth(addr, token);
        let response = post(
            addr,
            "/rpc",
            &headers,
            &call(method::TokensByModel::NAME, params),
        )
        .await;
        let result = &rpc_response(&response)["result"];
        assert_eq!(result, &cli);
        assert_eq!(result["summary"], by_session["summary"]);
        let data: bosun_api::TokensByModel = serde_json::from_value(result.clone()).unwrap();
        assert_eq!(data.summary.from_ms, Some(from));
        assert_eq!(data.summary.to_ms, Some(to));
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0].sums, data.summary.total);
        let rows = data.provider_rows.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].provider, "claude");
        assert_eq!(rows[0].sums.input, 120);
        assert_eq!(rows[1].provider, "codex");
        assert_eq!(rows[1].sums.input, 300);
        assert_eq!(data.summary.total.messages, 2);
        assert_eq!(data.summary.total.input, 420);
        assert_eq!(data.summary.total.output, 15);
        assert_eq!(data.summary.total.cache_read, 60);
        assert_eq!(data.summary.total.cache_write_5m, 20);
        assert_eq!(data.summary.total.cache_write_1h, 25);
        assert_eq!(
            data.summary.reference_model,
            bosun_core::DEFAULT_REFERENCE_MODEL
        );
        assert!(
            (data.summary.total.eqv - rows.iter().map(|row| row.sums.eqv).sum::<f64>()).abs()
                < 1e-6
        );
    })
    .await;
}

async fn seed_usage_bins(world: &World, boundary: i64, from: i64, to: i64) {
    let config = world.config();
    for (n, repo, provider, time, input, cached) in [
        (1, "sparse", "claude", boundary - 1, 100, 40),
        (2, "sparse", "claude", boundary, 200, 30),
        (3, "sparse", "codex", boundary, 300, 0),
        (4, "alpha", "claude", boundary, 1_000, 0),
        (5, "beta", "claude", boundary, 2_000, 0),
        (6, "sparse", "claude", from - 1, 3_000, 0),
        (7, "sparse", "claude", to, 4_000, 0),
    ] {
        let repo = &config.repos[repo];
        let mut writes = crate::view_tests::message(n, "window", time, input, cached);
        for write in &mut writes {
            match write {
                bosun_store::Write::SourceFile(file) => provider.clone_into(&mut file.provider),
                bosun_store::Write::Message { message, .. } => {
                    provider.clone_into(&mut message.provider);
                    message.cwd = repo.path.to_string_lossy().into_owned();
                    if n == 2 {
                        message.usage.tokens.cache_write_5m = 10;
                        message.usage.tokens.cache_write_1h = 20;
                    }
                }
                _ => unreachable!("the fixture is one source file and one message"),
            }
        }
        world.state.identities[&repo.identity]
            .store
            .writer()
            .write(writes)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn web_usage_bins_match_the_repo_bill_across_utc_days() {
    const DAY: i64 = 86_400_000;
    const BOUNDARY: i64 = 20_000 * DAY;
    let from = BOUNDARY - 1;
    let to = BOUNDARY + DAY + 1;
    let world =
        World::with_repos("", true, &[("alpha", "a"), ("sparse", "a"), ("beta", "b")]).await;
    seed_usage_bins(&world, BOUNDARY, from, to).await;
    let range = json!({"identity": "a", "from_ms": from, "to_ms": to});
    let cli = world.ok("tokens.by_repo", range.clone()).await;
    with_server(world, async move |addr, token| {
        let headers = auth(addr, token);
        let mut params = range;
        params["repo"] = json!("sparse");
        let reply = post(
            addr,
            "/rpc",
            &headers,
            &call("tokens.usage", params.clone()),
        )
        .await;
        let result = rpc_response(&reply)["result"].clone();
        let data: bosun_api::UsageReport = serde_json::from_value(result).unwrap();
        let cli_repo = cli["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["repo"]["name"] == "sparse")
            .unwrap();
        assert_eq!(
            serde_json::to_value(&data.models.summary.total).unwrap(),
            cli_repo["sums"]
        );
        assert_eq!(data.repositories, ["alpha", "sparse"]);
        assert_eq!(data.models.summary.total.input, 600);
        assert_eq!(data.buckets.len(), 3);
        assert_eq!(
            (data.buckets[0].from_ms, data.buckets[0].to_ms),
            (from, BOUNDARY)
        );
        assert_eq!(
            (data.buckets[1].from_ms, data.buckets[1].to_ms),
            (BOUNDARY, BOUNDARY + DAY)
        );
        assert_eq!(data.buckets[0].sums.cache_read, 40);
        assert_eq!(data.buckets[1].sums.cache_read, 30);
        assert_eq!(data.buckets[1].sums.cache_write_5m, 10);
        assert_eq!(data.buckets[1].sums.cache_write_1h, 20);
        assert_eq!(data.buckets[2].sums.messages, 0);
        assert_eq!(json!(data.buckets[0].sums.eqv), json!(102.0));
        assert_eq!(json!(data.buckets[1].sums.eqv), json!(554.0));
        assert_eq!(json!(data.models.summary.total.eqv), json!(656.0));

        params["provider"] = json!("codex");
        let reply = post(
            addr,
            "/rpc",
            &headers,
            &call("tokens.usage", params.clone()),
        )
        .await;
        let result = rpc_response(&reply)["result"].clone();
        let filtered: bosun_api::UsageReport = serde_json::from_value(result).unwrap();
        assert_eq!(filtered.provider.as_deref(), Some("codex"));
        let [model]: [bosun_api::ProviderModelRow; 1] =
            filtered.models.provider_rows.unwrap().try_into().unwrap();
        assert_eq!(model.provider, "codex");
        assert_eq!(filtered.models.summary.total.input, 300);
        assert_eq!(filtered.buckets[0].sums.messages, 0);
        assert_eq!(filtered.buckets[1].sums, filtered.models.summary.total);
        params["repo"] = json!("beta");
        let reply = post(
            addr,
            "/rpc",
            &headers,
            &call("tokens.usage", params.clone()),
        )
        .await;
        assert_eq!(rpc_response(&reply)["error"]["code"], code::INVALID_PARAMS);
        params["repo"] = json!("sparse");
        params["to_ms"] = json!(from + 7 * DAY + 1);
        let reply = post(addr, "/rpc", &headers, &call("tokens.usage", params)).await;
        assert_eq!(rpc_response(&reply)["error"]["code"], code::INVALID_PARAMS);
    })
    .await;
}

#[tokio::test]
async fn web_http_rejects_oversized_body() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let hello = call("hello", Value::Null);
        let headers = auth(addr, token);
        let body = format!("{hello}{}", " ".repeat(BODY_LIMIT - hello.len()));
        status(&post(addr, "/rpc", &headers, &body).await, 200);
        status(&post(addr, "/rpc", &headers, &format!("{body} ")).await, 413);
        let chunked = exchange(addr, format!(
            "POST /rpc HTTP/1.1\r\n{headers}Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n1\r\n \r\n0\r\n\r\n", body.len()
        )).await;
        status(&chunked, 413);
    }).await;
}

#[tokio::test]
async fn web_http_reads_synthetic_cards_and_serves_the_shell() {
    let world = World::with_queue("", true).await;
    for (identity, title) in [
        ("a", "Synthetic board card"),
        ("b", "Other identity's card"),
    ] {
        world.ok("card.new", json!({"identity": identity, "operator": TOKEN, "title": title, "body": "A synthetic draft."})).await;
    }
    with_server(world, async |addr, token| {
        let shell = get(addr, &format!("Host: {addr}\r\n")).await;
        status(&shell, 200);
        assert!(!shell.contains(token) && !shell.contains(TOKEN));

        let headers = format!("{}Origin: http://{addr}\r\n", auth(addr, token));
        let list = post(
            addr,
            "/rpc",
            &headers,
            &call("card.list", json!({"identity": "a"})),
        )
        .await;
        let result = rpc_response(&list);
        let cards = result["result"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["title"], "Synthetic board card");
        let show = post(
            addr,
            "/rpc",
            &headers,
            &call(
                "card.show",
                json!({"identity": "a", "card": cards[0]["card"]}),
            ),
        )
        .await;
        assert_eq!(rpc_response(&show)["result"]["body"], "A synthetic draft.");
        let chain = post(
            addr,
            "/rpc",
            &headers,
            &call(
                "card.blocker_chain",
                json!({"identity": "a", "card": cards[0]["card"]}),
            ),
        )
        .await;
        assert_eq!(
            rpc_response(&chain)["result"],
            json!({"identity": "a", "card": cards[0]["card"], "blockers": [], "truncated": false})
        );
        let hello = post(
            addr,
            "/rpc",
            &auth(addr, token),
            &call("hello", Value::Null),
        )
        .await;
        assert_eq!(
            rpc_response(&hello)["result"]["api_version"],
            bosun_api::API_VERSION
        );
    })
    .await;
}

const FIXTURE_JS: &str = "/assets/index-Nw4kGm7B.js";

#[tokio::test]
async fn web_assets_serve_fixture_without_build_tree() {
    let dir = tempfile::tempdir().unwrap();
    let dist = dir.path().join("dist");
    let assets = Bundle::fixture(dist.clone());
    std::fs::rename(&dist, dir.path().join("moved")).unwrap();
    assert!(!dist.exists());
    with_server_assets(
        World::with_queue("", true).await,
        Some(assets),
        async |addr, _| {
            let headers = format!("Host: {addr}\r\n");
            let shell = get(addr, &headers).await;
            status(&shell, 200);
            assert!(shell.contains(&format!("src=\"{FIXTURE_JS}\"")));
            assert!(shell.contains("script-src 'self'"));
            let script = get_path(addr, FIXTURE_JS, &headers).await;
            status(&script, 200);
            assert_eq!(
                script.split_once("\r\n\r\n").unwrap().1,
                include_str!("fixture/assets/index-Nw4kGm7B.js")
            );
            status(
                &get_path(addr, "/assets/../index.html", &headers).await,
                404,
            );
            status(&get_path(addr, "/assets/missing.js", &headers).await, 404);
            let wrong_origin = format!("{headers}Origin: https://example.invalid\r\n");
            status(&get_path(addr, FIXTURE_JS, &wrong_origin).await, 403);
        },
    )
    .await;
}

#[tokio::test]
async fn web_assets_serve_javascript_with_its_media_type() {
    let dir = tempfile::tempdir().unwrap();
    let assets = Bundle::fixture(dir.path().join("dist"));
    with_server_assets(
        World::with_queue("", true).await,
        Some(assets),
        async |addr, _| {
            let response = get_path(addr, FIXTURE_JS, &format!("Host: {addr}\r\n")).await;
            status(&response, 200);
            let (headers, _) = response.split_once("\r\n\r\n").unwrap();
            assert!(
                headers
                    .lines()
                    .any(|line| line == "content-type: text/javascript; charset=utf-8"),
                "{headers}"
            );
            assert!(
                headers
                    .lines()
                    .any(|line| line == "x-content-type-options: nosniff")
            );
        },
    )
    .await;
}

#[tokio::test]
async fn web_assets_serve_the_stub_without_a_bundle() {
    with_server_assets(
        World::with_queue("", true).await,
        Some(Bundle::empty()),
        async |addr, _| {
            let headers = format!("Host: {addr}\r\n");
            let shell = get(addr, &headers).await;
            status(&shell, 200);
            let (head, body) = shell.split_once("\r\n\r\n").unwrap();
            assert!(head.contains("content-type: text/html; charset=utf-8"));
            assert!(body.contains("<title>Bosun</title><body><main id=\"app\"></main>"));
            assert!(!body.contains("<script"));
            status(&get_path(addr, FIXTURE_JS, &headers).await, 404);
        },
    )
    .await;
}

#[tokio::test]
async fn web_http_refuses_foreign_origins_and_query_credentials() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let hello = call("hello", Value::Null);
        let headers = auth(addr, token);
        for origin in [
            "https://example.invalid".to_owned(),
            "null".to_owned(),
            format!("http://{addr}/"),
            format!("http://{addr}\r\nOrigin: http://{addr}"),
        ] {
            let headers = format!("{headers}Origin: {origin}\r\n");
            status(&post(addr, "/rpc", &headers, &hello).await, 403);
        }
        status(
            &get(
                addr,
                &format!("Host: {addr}\r\nOrigin: https://example.invalid\r\n"),
            )
            .await,
            403,
        );
        let target = format!("/rpc?token={token}");
        status(
            &post(addr, &target, &format!("Host: {addr}\r\n"), &hello).await,
            400,
        );
        status(&post(addr, &target, &headers, &hello).await, 400);
        status(
            &post(addr, &format!("http://{addr}/rpc"), &headers, &hello).await,
            400,
        );
    })
    .await;
}

#[tokio::test]
async fn web_http_uses_fixed_rpc_diagnostics() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let identity = "private-input".repeat(1000);
        let headers = auth(addr, token);
        let reply = post(
            addr,
            "/rpc",
            &headers,
            &call("card.list", json!({"identity": identity})),
        )
        .await;
        assert_eq!(
            rpc_response(&reply)["error"],
            json!({"code": code::UNKNOWN_IDENTITY, "message": "Unknown identity"})
        );
        assert!(!reply.contains("private-input"));
        let bad_version = json!({"jsonrpc": "1.0", "id": 7, "method": "hello"}).to_string();
        let reply = post(addr, "/rpc", &headers, &bad_version).await;
        assert_eq!(rpc_response(&reply)["error"]["code"], code::INVALID_REQUEST);
    })
    .await;
}

#[tokio::test]
async fn web_http_is_opt_in_and_reports_bind_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let operator_file = dir.path().join("operator.token");
    let mut config = bosun_config::parse("", &SystemProbe::new()).unwrap();
    assert!(
        Server::configured(&config, &operator_file)
            .await
            .unwrap()
            .is_none()
    );
    let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    config.daemon.web_port = Some(busy.local_addr().unwrap().port());
    let Err(error) = Server::configured(&config, &operator_file).await else {
        panic!("bound an occupied port");
    };
    assert!(error.contains("daemon.web_port: cannot listen on 127.0.0.1:"));
    assert!(!token_path(&operator_file).exists());
}
