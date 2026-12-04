//! The MCP host and the daemon each use a private duplex stream. The daemon speaks the
//! local API and records the wire requests, including the hello on each new connection.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bosun_api::API_VERSION;
use bosun_api::rpc::{ErrorObject, Request, Response, code};
use bosun_client::{Client, Error, framing};
use tokio::io::{BufReader, DuplexStream};
use tokio::task::JoinHandle;

use super::*;
use crate::server::Server;
use crate::{CREDENTIAL_VAR, Startup, startup};

mod batch_status;
mod page;
mod summary;

const IDENTITY: &str = "planning";
const OPERATOR: &str = "bosun-operator-synthetic-mcp-test";

enum Reply {
    Value(Value),
    Refuse,
    Error(ErrorObject),
    Drop,
    /// Read the request, wait, then close the connection without an answer.
    LateDrop(Duration),
    /// Read the request and keep the connection open without ever answering.
    Stall,
}

#[derive(Clone)]
struct Fake {
    script: Arc<Mutex<VecDeque<Vec<Reply>>>>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Fake {
    fn new(script: impl IntoIterator<Item = Vec<Reply>>) -> Self {
        Self {
            script: Arc::new(Mutex::new(script.into_iter().collect())),
            calls: Arc::default(),
        }
    }

    async fn serve(&self, stream: DuplexStream, replies: Vec<Reply>) {
        let mut stream = BufReader::new(stream);
        let hello = Reply::Value(
            json!({"api_version": API_VERSION, "daemon_version": "fixture", "pid": 1}),
        );
        for reply in std::iter::once(hello).chain(replies) {
            let line = framing::read_line(&mut stream).await.unwrap().unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            self.calls
                .lock()
                .unwrap()
                .push((request.method, request.params));
            let id = request.id.unwrap();
            let response = match reply {
                Reply::Value(value) => Response::result(id, value),
                Reply::Refuse => Response::error(
                    id,
                    ErrorObject::new(code::NOT_FOUND, format!("no card for {OPERATOR}")),
                ),
                Reply::Error(error) => Response::error(id, error),
                Reply::Drop => return,
                Reply::LateDrop(wait) => {
                    tokio::time::sleep(wait).await;
                    return;
                }
                Reply::Stall => std::future::pending().await,
            };
            framing::write_message(stream.get_mut(), &response)
                .await
                .unwrap();
        }
    }
}

impl Connect for Fake {
    async fn connect(&self) -> Result<Client, Error> {
        let replies = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected daemon connection");
        let (client, daemon) = tokio::io::duplex(16_384);
        let fake = self.clone();
        tokio::spawn(async move { fake.serve(daemon, replies).await });
        Client::over(Box::new(client)).await
    }
}

fn command(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn host(fake: &Fake) -> (BufReader<DuplexStream>, JoinHandle<Result<(), String>>) {
    host_with_options(fake, &[], || panic!("read-only mode used the token"))
}

fn create_host(fake: &Fake) -> (BufReader<DuplexStream>, JoinHandle<Result<(), String>>) {
    host_with_options(
        fake,
        &["--allow-backlog-create"],
        || Ok(OPERATOR.to_owned()),
    )
}

fn host_with_options(
    fake: &Fake,
    options: &[&str],
    read_operator: impl Fn() -> Result<String, String> + Send + 'static,
) -> (BufReader<DuplexStream>, JoinHandle<Result<(), String>>) {
    host_with(fake, options, read_operator, READ_TIMEOUT)
}

fn host_with(
    fake: &Fake,
    options: &[&str],
    read_operator: impl Fn() -> Result<String, String> + Send + 'static,
    read_timeout: Duration,
) -> (BufReader<DuplexStream>, JoinHandle<Result<(), String>>) {
    let mut args = command(&["board", "--identity", IDENTITY, "--endpoint", "fixture"]);
    args.extend(command(options));
    let Startup::Board(args) = startup(&args, || None).unwrap() else {
        panic!("the board command must select board mode");
    };
    assert_eq!(args.endpoint.as_deref(), Some("fixture"));
    let board = Board::new(
        fake.clone(),
        args.identity,
        args.allow_backlog_create.then_some(read_operator),
    )
    .with_read_timeout(read_timeout);
    let (host, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(async move {
        Server::new(board, "0")
            .serve(BufReader::new(read), write)
            .await
    });
    (BufReader::new(host), task)
}

async fn request(host: &mut BufReader<DuplexStream>, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    framing::write_message(host.get_mut(), &request)
        .await
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), framing::read_line(host))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&response).unwrap()
}

async fn call(host: &mut BufReader<DuplexStream>, name: &str, args: Value) -> Value {
    request(host, "tools/call", json!({"name": name, "arguments": args})).await
}

fn row() -> Value {
    json!({"card": 7, "repo": "demo", "title": "Plan the rollout", "column": "Ready",
        "labels": ["ops"], "rank": 10})
}

fn detail() -> Value {
    let mut card = row();
    card.as_object_mut().unwrap().extend(
        json!({
            "body": "Wait for the prerequisite cards.", "state": "ready", "item": "demo#7",
            "origin": "local", "revision": 3, "created_ms": 1, "updated_ms": 2,
            "journal": [], "daemon_comments": [], "history": [], "blocked_by": [3, 5]
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    card
}

fn structured(response: &Value) -> &Value {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    let data = &result["structuredContent"];
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), data);
    data
}

fn tool_error(response: &Value) -> &str {
    assert_eq!(response["result"]["isError"], true, "{response}");
    assert!(!response.to_string().contains(OPERATOR), "{response}");
    response["result"]["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn board_mcp_create_requires_opt_in() {
    let fake = Fake::new([]);
    let (mut host, task) = host(&fake);
    let listed = request(&mut host, "tools/list", json!({})).await;
    let refused = call(
        &mut host,
        CREATE,
        json!({"title": "Plan the rollout", "body": "Draft tasks"}),
    )
    .await;
    drop(host);
    task.await.unwrap().unwrap();
    assert!(
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != CREATE),
        "read-only board advertised creation: {listed}"
    );
    assert_eq!(refused["error"]["code"], code::INVALID_PARAMS, "{refused}");
    assert!(fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn board_mcp_create_is_pinned_to_backlog() {
    let fake = Fake::new([vec![Reply::Value(
        json!({"card": 8, "item": "demo#8", "warnings": [], "operator": OPERATOR}),
    )]]);
    let (mut host, task) = create_host(&fake);
    let listed = request(&mut host, "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [SEARCH, PAGE, LIST, SHOW, SUMMARY, BATCH_STATUS, CREATE]
    );
    let schema = &tools.last().unwrap()["inputSchema"];
    let properties = schema["properties"].as_object().unwrap();
    assert_eq!(properties.len(), 4);
    for key in ["title", "body", "repo", "labels"] {
        assert!(properties.contains_key(key));
    }
    assert_eq!(schema["required"], json!(["title", "body"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(!listed.to_string().contains(OPERATOR));

    let body = "Ready to run.\n\n```bosun\nverdict = 'cargo test'\n```";
    let args =
        json!({"title": "Plan the rollout", "body": body, "repo": "demo", "labels": ["ops"]});
    for (key, value) in [
        ("identity", json!("other")),
        ("column", json!("Ready")),
        ("issue", json!("demo#7")),
        ("operator", json!(OPERATOR)),
        ("token", json!(OPERATOR)),
        ("method", json!("card.move")),
        ("repo", json!(42)),
        ("labels", json!(["ops", 42])),
        ("title", Value::Null),
        ("body", Value::Null),
    ] {
        let mut invalid = args.clone();
        invalid[key] = value;
        let refused = call(&mut host, CREATE, invalid).await;
        assert_eq!(
            refused["error"]["code"],
            code::INVALID_PARAMS,
            "{key}: {refused}"
        );
        assert!(!refused.to_string().contains(OPERATOR), "{refused}");
    }
    assert!(fake.calls.lock().unwrap().is_empty());

    let created = call(&mut host, CREATE, args).await;
    assert_eq!(
        structured(&created),
        &json!({"identity": IDENTITY, "card": 8})
    );
    assert!(!created.to_string().contains(OPERATOR), "{created}");

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            (
                "card.new".to_owned(),
                json!({"identity": IDENTITY, "operator": OPERATOR, "title": "Plan the rollout",
                       "body": body, "repo": "demo", "labels": ["ops"], "column": "Backlog",
                       "role": "refs"}),
            ),
        ]
    );
}

#[tokio::test]
async fn board_mcp_does_not_replay_ambiguous_create() {
    let fake = Fake::new([vec![Reply::Drop], vec![Reply::Value(json!([]))]]);
    let (mut host, task) = create_host(&fake);
    let unconfirmed = call(
        &mut host,
        CREATE,
        json!({"title": "Plan the rollout", "body": "Draft tasks"}),
    )
    .await;
    {
        let calls = fake.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|(method, _)| method == "card.new")
                .count(),
            1,
            "an unconfirmed create must be sent only once",
        );
        assert_eq!(calls[1].1["labels"], json!([]));
        assert!(!calls[1].1.as_object().unwrap().contains_key("repo"));
    }
    let error = tool_error(&unconfirmed);
    assert!(
        error.contains("board_list_cards") && error.contains("before trying again"),
        "{unconfirmed}"
    );

    let list = call(&mut host, LIST, json!({})).await;
    assert_eq!(
        structured(&list),
        &json!({"identity": IDENTITY, "cards": []})
    );
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_mcp_create_omits_daemon_error_details() {
    let fake = Fake::new([vec![
        Reply::Error(ErrorObject::new(code::UNAUTHORIZED, OPERATOR)),
        Reply::Error(ErrorObject::new(code::FAILED, OPERATOR)),
        Reply::Value(json!({"card": OPERATOR, "warnings": []})),
    ]]);
    let (mut host, task) = create_host(&fake);
    let args = json!({"title": "Plan the rollout", "body": "Draft tasks"});
    let refused = call(&mut host, CREATE, args.clone()).await;
    assert!(tool_error(&refused).contains("operator token"));
    for _ in 0..2 {
        let uncertain = call(&mut host, CREATE, args.clone()).await;
        assert!(tool_error(&uncertain).contains("board_list_cards"));
    }
    drop(host);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_mcp_discovers_only_board_tools_and_maps_reads() {
    let fake = Fake::new([vec![
        Reply::Value(json!([row()])),
        Reply::Value(detail()),
        Reply::Refuse,
    ]]);
    let (mut host, task) = host(&fake);
    let init = request(
        &mut host,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let listed = request(&mut host, "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [SEARCH, PAGE, LIST, SHOW, SUMMARY, BATCH_STATUS]);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    assert!(fake.calls.lock().unwrap().is_empty());
    for commit_tool in [false, true] {
        let session = crate::server::tools(commit_tool);
        assert!(
            session
                .iter()
                .all(|tool| !tool["name"].as_str().unwrap().starts_with("board_")),
            "the per-session server gained a board tool"
        );
    }

    let list = call(&mut host, LIST, json!({"repo": "demo", "column": "Ready"})).await;
    assert_eq!(
        structured(&list),
        &json!({"identity": IDENTITY, "cards": [row()]})
    );
    let show = call(&mut host, SHOW, json!({"card": "C-7"})).await;
    assert_eq!(
        structured(&show),
        &json!({"identity": IDENTITY, "card": detail()})
    );
    let note = call(&mut host, "note", json!({"text": "fixture"})).await;
    assert_eq!(note["error"]["code"], -32602, "{note}");
    let missing = call(&mut host, SHOW, json!({"card": 9})).await;
    assert!(tool_error(&missing).contains("no card with that id in this identity"));

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            (
                "card.list".to_owned(),
                json!({"identity": IDENTITY, "repo": "demo", "column": "Ready", "archived": false})
            ),
            (
                "card.show".to_owned(),
                json!({"identity": IDENTITY, "card": 7})
            ),
            (
                "card.show".to_owned(),
                json!({"identity": IDENTITY, "card": 9})
            ),
        ]
    );
}

#[tokio::test]
async fn board_mcp_pins_identity_and_rejects_extra_arguments() {
    let fake = Fake::new([
        vec![Reply::Value(json!([row()])), Reply::Drop],
        vec![Reply::Value(detail())],
    ]);
    let (mut host, task) = host(&fake);
    for (name, args) in [
        (LIST, json!({"identity": "other"})),
        (LIST, json!({"operator": "fixture"})),
        (LIST, json!({"repo": 42})),
        (SEARCH, json!({"identity": "other"})),
        (SEARCH, json!({"query": "plan", "operator": "fixture"})),
        (SEARCH, json!({"body": "plan"})),
        (SEARCH, json!({"query": 7})),
        (SEARCH, json!({"column": ["Ready"]})),
        (SEARCH, json!({"limit": 0})),
        (SEARCH, json!({"limit": 51})),
        (SEARCH, json!({"limit": "5"})),
        (SEARCH, json!({"limit": 2.5})),
        (SHOW, json!({"card": 7, "identity": "other"})),
        (SHOW, json!({"card": 7, "operator": "fixture"})),
        (SHOW, json!({"card": 7, "archived": true})),
        (SHOW, json!({"card": "C--7"})),
        (SHOW, json!({"card": -7})),
    ] {
        let refused = call(&mut host, name, args.clone()).await;
        assert_eq!(refused["error"]["code"], -32602, "{name} {args}: {refused}");
    }
    assert!(fake.calls.lock().unwrap().is_empty());

    let list = call(&mut host, LIST, json!({})).await;
    assert_eq!(structured(&list)["identity"], IDENTITY);
    let show = call(&mut host, SHOW, json!({"card": 7})).await;
    assert_eq!(structured(&show)["identity"], IDENTITY);
    assert_eq!(structured(&show)["card"]["blocked_by"], json!([3, 5]));

    drop(host);
    task.await.unwrap().unwrap();
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [
            ("hello".to_owned(), json!({})),
            (
                "card.list".to_owned(),
                json!({"identity": IDENTITY, "archived": false})
            ),
            (
                "card.show".to_owned(),
                json!({"identity": IDENTITY, "card": 7})
            ),
            ("hello".to_owned(), json!({})),
            (
                "card.show".to_owned(),
                json!({"identity": IDENTITY, "card": 7})
            ),
        ]
    );
}

/// A synthetic board of imported size, in board order: by column, then rank.
fn imported_board(size: u64) -> Vec<Value> {
    let columns = ["Backlog", "Ready", "In progress", "Verify", "Done"];
    (1..=size)
        .map(|card| {
            let column = columns[usize::try_from(card * 5 / (size + 1)).unwrap()];
            let title = if card % 7 == 0 {
                format!("Plan the Rollout step {card}")
            } else {
                format!("Synthetic task {card}")
            };
            json!({"card": card, "repo": format!("demo-{}", card % 3), "title": title,
                "column": column, "labels": ["imported"], "rank": card * 10,
                "issue": format!("https://example.invalid/demo/issues/{card}")})
        })
        .collect()
}

fn compact(row: &Value) -> Value {
    json!({"card": row["card"], "repo": row["repo"], "title": row["title"],
        "column": row["column"], "rank": row["rank"]})
}

#[tokio::test]
async fn board_search_bounds_its_results() {
    let board = imported_board(600);
    let rollout: Vec<Value> = board
        .iter()
        .filter(|row| row["title"].as_str().unwrap().contains("Rollout"))
        .take(5)
        .cloned()
        .collect();
    let fake = Fake::new([vec![
        Reply::Value(json!(board)),
        Reply::Value(json!(board)),
        Reply::Value(json!(board)),
        Reply::Value(json!(board)),
        Reply::Value(json!(rollout)),
        Reply::Value(json!(rollout)),
        Reply::Value(json!(board)),
    ]]);
    let (mut host, task) = host(&fake);
    let listed = request(&mut host, "tools/list", json!({})).await;
    let schema = &listed["result"]["tools"][0]["inputSchema"];
    assert_eq!(listed["result"]["tools"][0]["name"], SEARCH);
    assert_eq!(
        schema["properties"]["limit"],
        json!({"type": "integer", "minimum": 1, "maximum": 50, "default": 20,
            "description": "Most rows to return."})
    );
    let keys: Vec<_> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 4, "{schema}");
    assert_eq!(schema["additionalProperties"], false);

    let first = call(&mut host, SEARCH, json!({})).await;
    let expected: Vec<Value> = board.iter().take(20).map(compact).collect();
    assert_eq!(
        structured(&first),
        &json!({"identity": IDENTITY, "cards": expected, "has_more": true})
    );
    assert!(!first.to_string().contains("example.invalid"));

    let widest = call(&mut host, SEARCH, json!({"limit": 50})).await;
    let expected: Vec<Value> = board.iter().take(50).map(compact).collect();
    assert_eq!(structured(&widest)["cards"], json!(expected));
    assert_eq!(structured(&widest)["has_more"], true);

    let none = call(&mut host, SEARCH, json!({"query": "no such title"})).await;
    assert_eq!(
        structured(&none),
        &json!({"identity": IDENTITY, "cards": [], "has_more": false})
    );

    let by_id = call(&mut host, SEARCH, json!({"query": "C-123"})).await;
    assert_eq!(structured(&by_id)["cards"], json!([compact(&board[122])]));
    assert_eq!(structured(&by_id)["has_more"], false);

    let args = json!({"query": "rollout", "repo": "demo-1", "column": "Ready", "limit": 5});
    let exact = call(&mut host, SEARCH, args).await;
    let expected: Vec<Value> = rollout.iter().map(compact).collect();
    assert_eq!(structured(&exact)["cards"], json!(expected));
    assert_eq!(structured(&exact)["has_more"], false);
    let short = call(&mut host, SEARCH, json!({"query": "ROLLOUT", "limit": 4})).await;
    assert_eq!(structured(&short)["cards"], json!(expected[..4]));
    assert_eq!(structured(&short)["has_more"], true);

    // Both old tools still read the whole board.
    let list = call(&mut host, LIST, json!({})).await;
    assert_eq!(structured(&list)["cards"].as_array().unwrap().len(), 600);

    drop(host);
    task.await.unwrap().unwrap();
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 8);
    assert!(calls[1..].iter().all(|(method, _)| method == "card.list"));
    assert_eq!(
        calls[5].1,
        json!({"identity": IDENTITY, "repo": "demo-1", "column": "Ready", "archived": false})
    );
}

#[tokio::test]
async fn board_read_timeout_discards_connection() {
    let deadline = Duration::from_millis(1_000);
    let fake = Fake::new([
        // The first answer is lost late, and the reconnect stalls.
        vec![Reply::LateDrop(Duration::from_millis(800))],
        vec![Reply::Stall],
        vec![Reply::Value(json!([row()])), Reply::Value(detail())],
    ]);
    let (mut host, task) = host_with(
        &fake,
        &[],
        || panic!("read-only mode used the token"),
        deadline,
    );
    let started = std::time::Instant::now();
    let timed_out = call(&mut host, SEARCH, json!({"query": "plan"})).await;
    let elapsed = started.elapsed();
    assert!(tool_error(&timed_out).contains("in time"), "{timed_out}");
    assert!(
        elapsed >= deadline && elapsed < Duration::from_millis(1_600),
        "the reconnect extended the deadline: {elapsed:?}"
    );

    let list = call(&mut host, LIST, json!({})).await;
    assert_eq!(structured(&list)["cards"], json!([row()]));
    let show = call(&mut host, SHOW, json!({"card": 7})).await;
    assert_eq!(structured(&show)["card"], detail());

    drop(host);
    task.await.unwrap().unwrap();
    let calls = fake.calls.lock().unwrap();
    let hellos = calls.iter().filter(|(method, _)| method == "hello").count();
    assert_eq!(
        hellos, 3,
        "the read after a timeout must open a fresh connection"
    );
}

#[tokio::test]
async fn board_read_failures_omit_daemon_details() {
    let fake = Fake::new([vec![
        Reply::Error(ErrorObject::new(code::FAILED, OPERATOR)),
        Reply::Error(ErrorObject::new(code::UNKNOWN_IDENTITY, OPERATOR)),
        Reply::Error(ErrorObject::new(code::INVALID_PARAMS, OPERATOR)),
    ]]);
    let (mut host, task) = host(&fake);
    for name in [SEARCH, LIST, SHOW] {
        let args = if name == SHOW {
            json!({"card": 7})
        } else {
            json!({})
        };
        let failed = call(&mut host, name, args).await;
        tool_error(&failed);
    }
    drop(host);
    task.await.unwrap().unwrap();
}

#[test]
fn board_mcp_refuses_agent_credentials() {
    let args = command(&["board", "--identity", IDENTITY, "--allow-backlog-create"]);
    for credential in ["synthetic-session-credential", ""] {
        let Err(error) = startup(&args, || Some(OsString::from(credential))) else {
            panic!("a set session credential must prevent board mode from starting");
        };
        assert!(error.contains(CREDENTIAL_VAR), "{error}");
        assert!(!error.contains("synthetic-session-credential"), "{error}");
    }
    assert!(matches!(startup(&args, || None), Ok(Startup::Board(_))));
}

#[test]
fn board_mcp_requires_an_identity_and_accepts_only_board_flags() {
    for args in [
        &["board"][..],
        &["board", "--identity"],
        &["board", "--identity", "--endpoint", "fixture"],
        &["board", "--identity", IDENTITY, "--identity", "other"],
        &["board", "--identity", IDENTITY, "--item", "demo#7"],
        &["board", "--identity", IDENTITY, "--commit-tool"],
        &[
            "board",
            "--identity",
            IDENTITY,
            "--allow-backlog-create",
            "--allow-backlog-create",
        ],
        &["--item", "demo#7", "--allow-backlog-create"],
    ] {
        assert!(startup(&command(args), || None).is_err(), "{args:?}");
    }
}
