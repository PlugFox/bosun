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

enum Reply {
    Value(Value),
    Refuse,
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
    let args = command(&["board", "--identity", IDENTITY, "--endpoint", "fixture"]);
    let Startup::Board(args) = startup(&args, || None).unwrap() else {
        panic!("the board command must select board mode");
    };
    assert_eq!(args.endpoint.as_deref(), Some("fixture"));
    let board = Board::new(fake.clone(), args.identity);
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
    let args = command(&["board", "--identity", IDENTITY]);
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
    ] {
        assert!(startup(&command(args), || None).is_err(), "{args:?}");
    }
}
