//! The browser's session exchange and operator actions against synthetic cards.

use super::*;

fn browser_headers(addr: SocketAddr, token: &str) -> String {
    format!("{}Origin: http://{addr}\r\n", auth(addr, token))
}

async fn sign_in(addr: SocketAddr, token: &str) -> String {
    let reply = post(addr, "/session", &browser_headers(addr, token), "{}").await;
    status(&reply, 204);
    let cookie = reply
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .expect("the session exchange sets a cookie");
    assert!(cookie.contains("; HttpOnly; SameSite=Strict"));
    assert!(cookie.contains("; Max-Age=1800;"));
    assert!(cookie.contains("; Path=/rpc;"));
    assert!(!cookie.contains(token) && !cookie.contains(TOKEN));
    cookie.split_once(';').unwrap().0.to_owned()
}

async fn browser_rpc(addr: SocketAddr, headers: &str, name: &str, params: Value) -> Value {
    rpc_response(&post(addr, "/rpc", headers, &call(name, params)).await)
}

async fn assert_empty_board(addr: SocketAddr, token: &str) {
    let list = browser_rpc(
        addr,
        &auth(addr, token),
        "card.list",
        json!({"identity": "a"}),
    )
    .await;
    assert_eq!(list["result"], json!([]));
}

#[tokio::test]
async fn web_http_write_requires_cookie_and_bearer() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = browser_headers(addr, token);
        let body = call(
            "card.new",
            json!({"identity": "a", "title": "Draft", "body": ""}),
        );
        let forged = format!("{}=invalid", cookie.split_once('=').unwrap().0);
        for headers in [
            headers.clone(),
            format!("{headers}Cookie: {forged}\r\n"),
            format!("{headers}Cookie: {cookie}; {forged}\r\n"),
            format!("Host: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\n"),
            format!("{}Cookie: {cookie}\r\n", browser_headers(addr, "incorrect")),
        ] {
            status(&post(addr, "/rpc", &headers, &body).await, 401);
        }
        assert_empty_board(addr, token).await;
    })
    .await;
}

#[tokio::test]
async fn web_http_write_requires_same_origin() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", auth(addr, token));
        let body = call(
            "card.new",
            json!({"identity": "a", "title": "Draft", "body": ""}),
        );
        let missing = post(addr, "/rpc", &headers, &body).await;
        let foreign = post(
            addr,
            "/rpc",
            &format!("{headers}Origin: https://example.invalid\r\n"),
            &body,
        )
        .await;
        status(&missing, 403);
        status(&foreign, 403);
        let duplicate = format!("{headers}Origin: http://{addr}\r\nOrigin: http://{addr}\r\n");
        status(&post(addr, "/rpc", &duplicate, &body).await, 403);
        assert_empty_board(addr, token).await;
    })
    .await;
}

#[tokio::test]
async fn web_http_write_rejects_non_operator_board_columns() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let result = browser_rpc(
            addr,
            &headers,
            "card.new",
            json!({
                "identity": "a", "repo": "alpha", "title": "Draft", "body": "", "column": "Ready",
            }),
        )
        .await;
        let card = result["result"]["card"].as_u64().unwrap();
        for column in ["Done", "In progress", "Verify", "Needs you", "ready"] {
            let response = browser_rpc(
                addr,
                &headers,
                "card.move",
                json!({
                    "identity": "a", "card": card, "column": column,
                }),
            )
            .await;
            assert_eq!(response["error"]["code"], code::INVALID_PARAMS, "{column}");
        }
        let denied = browser_rpc(
            addr,
            &headers,
            "card.comment",
            json!({
                "identity": "a", "card": card, "operator": TOKEN, "body": "Generic write",
            }),
        )
        .await;
        assert_eq!(denied["error"]["code"], code::METHOD_NOT_FOUND);
        let show = browser_rpc(
            addr,
            &auth(addr, token),
            "card.show",
            json!({"identity": "a", "card": card}),
        )
        .await;
        assert_eq!(show["result"]["column"], "Backlog");
        assert_eq!(show["result"]["journal"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn web_http_write_session_exchange_requires_browser_headers_and_json() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let headers = browser_headers(addr, token);
        for (request_headers, code) in [
            (auth(addr, token), 403),
            (format!("{}Origin: https://example.invalid\r\n", auth(addr, token)), 403),
            (browser_headers(addr, TOKEN), 401),
            (format!("Host: localhost:{}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {token}\r\n", addr.port()), 403),
        ] {
            let response = post(addr, "/session", &request_headers, "{}").await;
            status(&response, code);
            assert!(!response.contains("set-cookie:"));
        }
        let bad = post(addr, "/session", &headers, "[]").await;
        status(&bad, 400);
        assert!(!bad.contains("set-cookie:"));
        let plain = exchange(addr, format!(
            "POST /session HTTP/1.1\r\n{headers}Content-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
        )).await;
        status(&plain, 415);
        assert!(!plain.contains("set-cookie:"));

        let cookie = sign_in(addr, token).await;
        let body = call("card.new", json!({"identity": "a", "title": "Draft", "body": ""}));
        let plain = exchange(addr, format!(
            "POST /rpc HTTP/1.1\r\n{headers}Cookie: {cookie}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )).await;
        status(&plain, 415);
        assert_empty_board(addr, token).await;
    }).await;
}

#[tokio::test]
async fn web_http_write_persists_edits_and_reports_ready_lint() {
    with_server(World::with_queue("", true).await, async |addr, token| {
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let created = browser_rpc(
            addr,
            &headers,
            "card.new",
            json!({
                "identity": "a", "repo": "alpha", "title": "Draft", "body": "A draft.",
            }),
        )
        .await;
        let card = created["result"]["card"].as_u64().unwrap();
        let show_params = json!({"identity": "a", "card": card});
        let list_params = json!({"identity": "a", "repo": "alpha"});

        let ready = json!({"identity": "a", "card": card, "column": "Ready"});
        let refused = browser_rpc(addr, &headers, "card.move", ready.clone()).await;
        assert_eq!(refused["error"]["code"], code::FAILED);
        assert_eq!(refused["error"]["data"][0]["severity"], "error");
        assert!(
            refused["error"]["data"][0]["message"]
                .as_str()
                .unwrap()
                .contains("no ```bosun")
        );
        let read_headers = auth(addr, token);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params.clone()).await;
        assert_eq!(list["result"][0]["column"], "Backlog");

        let body = "A change.\n\n```bosun\nverdict = 'true'\n```\n";
        let edited = browser_rpc(
            addr,
            &headers,
            "card.edit",
            json!({
                "identity": "a", "card": card, "title": "Edited draft", "body": body,
            }),
        )
        .await;
        assert_eq!(edited["result"]["card"], card);
        let shown = browser_rpc(addr, &read_headers, "card.show", show_params).await;
        assert_eq!(shown["result"]["title"], "Edited draft");
        assert_eq!(shown["result"]["body"], body);

        let moved = browser_rpc(addr, &headers, "card.move", ready).await;
        assert_eq!(moved["result"]["card"], card);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params.clone()).await;
        assert_eq!(list["result"][0]["column"], "Ready");

        let moved = browser_rpc(
            addr,
            &headers,
            "card.move",
            json!({
                "identity": "a", "card": card, "column": "Backlog",
            }),
        )
        .await;
        assert_eq!(moved["result"]["card"], card);
        let list = browser_rpc(addr, &read_headers, "card.list", list_params).await;
        assert_eq!(list["result"][0]["column"], "Backlog");
    })
    .await;
}
