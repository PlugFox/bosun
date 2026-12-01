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

const IDENTITY: &str = "planning";
const OPERATOR: &str = "bosun-operator-synthetic-mcp-test";

enum Reply {
    Value(Value),
    Refuse,
    Error(ErrorObject),
    Drop,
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
                    ErrorObject::new(code::NOT_FOUND, "no card in this identity"),
                ),
                Reply::Error(error) => Response::error(id, error),
                Reply::Drop => return,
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
    );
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
    assert_eq!(names, [LIST, SHOW, CREATE]);
    let schema = &tools[2]["inputSchema"];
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
    assert_eq!(names, ["board_list_cards", "board_show_card"]);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    assert!(fake.calls.lock().unwrap().is_empty());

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
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert!(
        missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no card in this identity")
    );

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
