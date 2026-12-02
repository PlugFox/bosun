use std::io::Write as _;
use std::path::{Path, PathBuf};

use bosun_store::{Options as StoreOptions, SessionToolRow, Store, UsageRow};
use serde_json::json;

use super::*;
use crate::line::{Batch, Drift, parse_lines};
use crate::testing::{Sums, cases, expected, files, fixtures, relative, roots, totals};
use crate::{Assembly, Ingest, Options};

const TWO_TURNS_THREAD: &str = "00000000-0000-4000-8000-014100000000";
const REPO_A: &str = r"C:\fixture\repo-a";
const REPO_B: &str = r"C:\fixture\repo-b";
const LIMITS_START_MS: i64 = 947_980_800_000;
const FIVE_HOUR_RESET_MS: i64 = 947_998_800_000;
const WEEK_RESET_MS: i64 = 948_585_600_000;
const FIRST_TOOL: &str = "toolu_000000000000000017100001";

fn case(name: &str) -> PathBuf {
    fixtures().join(PROVIDER).join(name)
}

fn rollout(case: &Path) -> PathBuf {
    let paths = files(&case.join("sessions"));
    assert_eq!(paths.len(), 1);
    paths.into_iter().next().unwrap()
}

fn source(path: &Path, sessions: &Path) -> Source {
    Source {
        file: relative(path, sessions),
        window: Parser.locate(path).unwrap().window,
    }
}

fn parse_fixture(name: &str) -> (Source, Batch) {
    let case = case(name);
    let path = rollout(&case);
    let source = source(&path, &case.join("sessions"));
    let batch = parse_lines(&Parser, &source, 0, &std::fs::read(&path).unwrap());
    (source, batch)
}

fn messages(batch: &Batch) -> impl Iterator<Item = &Message> {
    batch.records().map(|record| {
        let Record::Message(message) = record else {
            panic!("unexpected record: {record:?}");
        };
        message
    })
}

fn reported(window_minutes: u32, used_bp: u32, reset_ms: Option<i64>, second: i64) -> LimitSample {
    LimitSample {
        provider: PROVIDER.to_owned(),
        bucket: "codex".to_owned(),
        window_minutes,
        used_bp,
        reset_ms,
        observed_ms: LIMITS_START_MS + second * 1_000,
    }
}

fn records_at(batch: &Batch, index: usize) -> &[Record] {
    let outcome = &batch.lines[index].outcome;
    let Outcome::Records(records) = outcome else {
        panic!("expected records on line {index}: {outcome:?}");
    };
    records
}

#[test]
fn a_token_count_yields_a_sample_per_reported_window() {
    let (_, batch) = parse_fixture("limits");
    assert_eq!(
        records_at(&batch, 0),
        [
            Record::LimitSample(reported(300, 1_250, Some(FIVE_HOUR_RESET_MS), 1)),
            Record::LimitSample(reported(10_080, 4_000, Some(WEEK_RESET_MS), 1)),
        ]
    );
}

#[test]
fn a_window_is_known_by_its_length_not_its_slot() {
    let (_, batch) = parse_fixture("limits");
    assert_eq!(
        records_at(&batch, 1),
        [Record::LimitSample(reported(
            10_080,
            4_100,
            Some(WEEK_RESET_MS),
            2
        ))]
    );
}

#[test]
fn a_null_slot_or_null_limits_yields_no_sample_and_no_gap() {
    let (_, batch) = parse_fixture("limits");
    assert_eq!(records_at(&batch, 1).len(), 1);
    assert_eq!(records_at(&batch, 2), []);
    assert_eq!(batch.gaps().count(), 0);
    assert_eq!(batch.drift(Parser.usage_type()), Drift::default());
}

#[test]
fn a_sample_without_a_reset_is_kept() {
    let (_, batch) = parse_fixture("limits");
    assert_eq!(
        records_at(&batch, 3),
        [Record::LimitSample(reported(300, 10_000, None, 4))]
    );
}

#[test]
fn samples_require_a_timestamp_and_both_window_fields() {
    let (source, _) = parse_fixture("limits");
    let mut line = json!({
        "type": "event_msg",
        "payload": {"type": "token_count", "rate_limits": {
            "limit_id": "é".repeat(65),
            "primary": {"used_percent": 100.5, "window_minutes": 300},
            "secondary": {"used_percent": 12.506, "window_minutes": 60},
        }},
    });
    let parse = |line: &Value| Parser.parse_line(&source, 0, line.to_string().as_bytes());
    assert_eq!(parse(&line), Outcome::Records(vec![]));
    line["timestamp"] = json!("2000-01-16T00:00:01.000Z");
    let mut primary = reported(300, 10_000, None, 1);
    primary.bucket = "é".repeat(64);
    let secondary = LimitSample {
        window_minutes: 60,
        used_bp: 1_251,
        ..primary.clone()
    };
    assert_eq!(
        parse(&line),
        Outcome::Records(vec![
            Record::LimitSample(primary),
            Record::LimitSample(secondary.clone()),
        ])
    );
    for slot in [
        json!({"window_minutes": 300}),
        json!({"used_percent": 50}),
        json!({"used_percent": "50", "window_minutes": 300}),
        json!({"used_percent": 50, "window_minutes": 0}),
        json!({"used_percent": 50, "window_minutes": 1.5}),
        json!({"used_percent": 50, "window_minutes": u64::from(u32::MAX) + 1}),
    ] {
        line["payload"]["rate_limits"]["primary"] = slot;
        assert_eq!(
            parse(&line),
            Outcome::Records(vec![Record::LimitSample(secondary.clone())])
        );
    }
}

#[test]
fn a_rollout_is_located_by_the_thread_id_in_its_name() {
    let path = rollout(&case("two-turns"));
    assert_eq!(
        Parser.locate(&path),
        Some(Located {
            window: WindowKey {
                session_id: TWO_TURNS_THREAD.to_owned(),
                agent_id: None,
            },
            kind: FileKind::Transcript,
        })
    );
    assert_eq!(Parser.meta_path(&path), None);
    for name in [
        "rollout-2000-01-14T00-00-00.jsonl",
        "rollout-2000-01-14T00-00-00-00000000-0000-4000-8000-01410000000g.jsonl",
        "rollout-00000000-0000-4000-8000-014100000000.jsonl",
        "auth.json",
    ] {
        assert_eq!(Parser.locate(&path.with_file_name(name)), None, "{name}");
    }
}

#[test]
fn a_usage_record_bills_one_message_with_its_turns_model_and_cwd() {
    let (source, batch) = parse_fixture("two-turns");
    assert_eq!(batch.gaps().count(), 0);
    let messages: Vec<_> = messages(&batch).collect();
    let expected = [
        ("resp_000000000000000014100001", "gpt-6.2-sol", REPO_A, 2),
        ("resp_000000000000000014100002", "gpt-6.2-sol", REPO_A, 6),
        ("resp_000000000000000014100003", "gpt-6.1-terra", REPO_B, 8),
    ];
    assert_eq!(messages.len(), expected.len());
    for (message, (id, model, cwd, sec)) in messages.into_iter().zip(expected) {
        assert_eq!(message.id, id);
        assert_eq!(message.model, model);
        assert_eq!(message.cwd, cwd);
        assert_eq!(message.provider, PROVIDER);
        assert_eq!(message.origin.window, source.window);
        assert_eq!(message.origin.file, source.file);
        assert_eq!(message.origin.ts_ms, 947_808_000_000 + sec * 1000);
        assert!(message.tool_calls.is_empty());
    }
}

#[test]
fn cached_and_written_input_are_taken_out_of_input() {
    let (_, batch) = parse_fixture("two-turns");
    let usage = &messages(&batch).next().unwrap().usage;
    assert_eq!(
        usage.tokens,
        Tokens {
            input: 12,
            cache_write_5m: 3,
            cache_write_1h: 0,
            cache_read: 5,
            output: 7,
        }
    );
    assert_eq!(
        usage.raw,
        json!({
            "input_tokens": 20, "cached_input_tokens": 5, "cache_write_input_tokens": 3,
            "output_tokens": 7, "reasoning_output_tokens": 2, "total_tokens": 27,
        })
    );
    let mut usage = usage.raw.clone();
    usage["input_tokens"] = json!(6);
    assert_eq!(tokens(&usage).unwrap().input, 0);
}

#[test]
fn a_usage_record_before_any_turn_context_is_a_gap() {
    let (_, batch) = parse_fixture("no-context");
    let gaps: Vec<_> = batch.gaps().collect();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, "no turn context before the usage");
    assert_eq!(gaps[0].record_type.as_deref(), Parser.usage_type());
    assert_eq!(batch.lines[0].ts_ms, Some(947_894_400_000));
    let messages: Vec<_> = messages(&batch).collect();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, "resp_000000000000000015100002");
    assert_eq!(
        batch.drift(Parser.usage_type()),
        Drift {
            unknown: 0,
            usage: 2,
            unbilled: 1,
        }
    );
}

#[test]
fn the_fixtures_sum_to_their_hand_written_oracles() {
    for case in cases(PROVIDER) {
        let oracle = case.join("expected.json");
        if !oracle.is_file() {
            continue;
        }
        let sessions = case.join("sessions");
        let mut assembly = Assembly::default();
        for path in files(&sessions) {
            let source = source(&path, &sessions);
            let batch = parse_lines(&Parser, &source, 0, &std::fs::read(&path).unwrap());
            for record in batch.records() {
                assembly.add(record.clone());
            }
        }
        let messages = assembly.messages();
        assert_eq!(
            totals(&messages, &roots(&case)),
            expected(&case),
            "{}",
            case.display()
        );

        let mut by_model = BTreeMap::<&str, Sums>::new();
        for message in &messages {
            by_model
                .entry(&message.model)
                .or_default()
                .add(message.usage.tokens);
        }
        let oracle: Value = serde_json::from_slice(&std::fs::read(oracle).unwrap()).unwrap();
        let expected_models = oracle["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (entry["model"].as_str().unwrap(), Sums::from_json(entry)))
            .collect();
        assert_eq!(by_model, expected_models, "{}", case.display());
    }
}

#[test]
fn the_usage_records_still_bill_beside_the_samples() {
    let (_, usage) = parse_fixture("two-turns");
    let (_, limits) = parse_fixture("limits");
    let mut assembly = Assembly::default();
    for record in limits.records().chain(usage.records()) {
        assembly.add(record.clone());
    }
    let fixture = case("two-turns");
    assert_eq!(
        totals(&assembly.messages(), &roots(&fixture)),
        expected(&fixture)
    );
    assert_eq!(
        assembly.limit_samples().cloned().collect::<Vec<_>>(),
        [
            reported(300, 1_250, Some(FIVE_HOUR_RESET_MS), 1),
            reported(10_080, 4_000, Some(WEEK_RESET_MS), 1),
            reported(10_080, 4_100, Some(WEEK_RESET_MS), 2),
            reported(300, 10_000, None, 4),
        ]
    );
}

/// The path for a temporary copy of the fixture's rollout, with the same dated directories.
fn copy_target(dir: &Path, fixture: &Path) -> PathBuf {
    let path = rollout(fixture);
    let target = dir.join(path.strip_prefix(fixture).unwrap());
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    target
}

async fn open(dir: &Path) -> Store {
    Store::open(dir.join("bosun.db"), StoreOptions::default())
        .await
        .unwrap()
}

async fn stored_usage(store: &Store) -> Vec<UsageRow> {
    store.reader().usage(0, i64::MAX).await.unwrap().1
}

#[tokio::test]
async fn codex_tool_wait_pairs_by_call_id() {
    let fixture = case("tool-wait");
    let rollout = rollout(&fixture);
    let thread = Parser.locate(&rollout).unwrap().window.session_id;
    let bytes = std::fs::read(rollout).unwrap();
    let split = bytes
        .split_inclusive(|&byte| byte == b'\n')
        .take(2)
        .map(<[u8]>::len)
        .sum::<usize>();
    let dir = tempfile::tempdir().unwrap();
    let target = copy_target(dir.path(), &fixture);
    let root = dir.path().join("sessions");
    let options = Options {
        read_limit: 256,
        ..Options::default()
    };
    // The first result is incomplete when the checkpoint is committed.
    std::fs::write(&target, &bytes[..split + 20]).unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(Parser, root.clone(), &store, options.clone());
    let first = ingest.scan().await.unwrap();
    assert_eq!(first.failed, []);
    assert_eq!(first.parsed_bytes, split as u64);
    let pending = store
        .reader()
        .session_tools(PROVIDER, &[&thread])
        .await
        .unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|call| !call.result_seen));
    drop(ingest);
    store.close().await.unwrap();

    std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .unwrap()
        .write_all(&bytes[split + 20..])
        .unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(Parser, root, &store, options);
    let resumed = ingest.scan().await.unwrap();
    assert_eq!(resumed.failed, []);
    assert_eq!(resumed.restarted, 0);

    let expected = tool_wait_rows(&thread);
    let reader = store.reader();
    assert_eq!(
        reader.session_tools(PROVIDER, &[&thread]).await.unwrap(),
        expected
    );
    assert_eq!(ingest.reingest().await.unwrap().failed, []);
    assert_eq!(
        reader.session_tools(PROVIDER, &[&thread]).await.unwrap(),
        expected
    );
    assert_eq!(stored_usage(&store).await, []);
    drop(ingest);
    store.close().await.unwrap();
    let database = std::fs::read(dir.path().join("bosun.db")).unwrap();
    for sentinel in [
        "SYNTHETIC_ARGUMENT_SENTINEL",
        "SYNTHETIC_OUTPUT_SENTINEL",
        "/fixture/private-bin",
        "/fixture/private bin",
    ] {
        assert!(
            !database
                .windows(sentinel.len())
                .any(|part| part == sentinel.as_bytes())
        );
    }
}

fn tool_wait_rows(thread: &str) -> [SessionToolRow; 5] {
    const START: i64 = 948_067_200_000;
    let row = |number: u32,
               name: Option<&str>,
               head: Option<&str>,
               call: Option<i64>,
               result: Option<i64>,
               result_seen| {
        let at = |second: i64| START + second * 1_000;
        SessionToolRow {
            session: thread.to_owned(),
            call_id: format!("toolu_{:024}", 17_100_000 + number),
            name: name.map(str::to_owned),
            head: head.map(str::to_owned),
            call_ts_ms: call.map(at),
            result_ts_ms: result.map(at),
            result_seen,
        }
    };
    [
        row(
            1,
            Some("exec_command"),
            Some("cargo"),
            Some(1),
            Some(20),
            true,
        ),
        row(2, Some("exec_command"), Some("rg"), Some(5), Some(9), true),
        row(3, Some("exec_command"), Some("git"), Some(21), None, false),
        row(4, None, None, None, Some(15), true),
        row(5, Some("apply_patch"), None, Some(12), None, true),
    ]
}

#[test]
fn codex_tool_wait_leaves_an_unstamped_call_unknown_and_scrubs_its_head() {
    let (source, _) = parse_fixture("tool-wait");
    let token = format!("ghp_{}", "a".repeat(36));
    let bytes = format!(
        "{}\n{}\n",
        json!({"timestamp": "2000-01-17T00:00:02.000Z", "type": "turn_context",
               "payload": {"model": "synthetic"}}),
        json!({"type": "response_item", "payload": {"type": "local_shell_call",
               "call_id": "call_test", "action": {"command": [format!("/fixture/{token}"), "argument"]}}})
    );
    let batch = parse_lines(&Parser, &source, 0, bytes.as_bytes());
    let [Record::SessionTool(tool)] = records_at(&batch, 1) else {
        panic!("expected a session tool call");
    };
    assert_eq!(tool.ts_ms, None);
    assert_eq!(
        tool.event,
        SessionToolEvent::Call {
            name: "local_shell_call".to_owned(),
            head: Some("[redacted]".to_owned())
        }
    );
}

#[tokio::test]
async fn codex_tool_wait_keeps_a_result_seen_before_its_call_in_its_own_thread() {
    let fixture = case("tool-wait");
    let dir = tempfile::tempdir().unwrap();
    let target = copy_target(dir.path(), &fixture);
    let thread = Parser.locate(&target).unwrap().window.session_id;
    let other_thread = "00000000-0000-4000-8000-017100000001";
    let other_target =
        target.with_file_name(format!("rollout-2000-01-17T00-00-00-{other_thread}.jsonl"));
    let text = std::fs::read_to_string(rollout(&fixture)).unwrap();
    let call = text.lines().find(|line| line.contains(FIRST_TOOL)).unwrap();
    let result = text
        .lines()
        .rev()
        .find(|line| line.contains(FIRST_TOOL))
        .unwrap();
    std::fs::write(&other_target, format!("{call}\n")).unwrap();
    std::fs::write(&target, format!("{result}\n")).unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(
        Parser,
        dir.path().join("sessions"),
        &store,
        Options::default(),
    );
    assert_eq!(ingest.scan().await.unwrap().failed, []);
    let reader = store.reader();
    let early = reader
        .session_tools(PROVIDER, &[&thread, other_thread])
        .await
        .unwrap();
    assert_eq!(early.len(), 2);
    assert!(early[0].name.is_none() && early[0].result_seen);
    assert!(early[1].name.is_some() && !early[1].result_seen);

    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(target)
            .unwrap(),
        "{call}"
    )
    .unwrap();
    assert_eq!(ingest.scan().await.unwrap().failed, []);
    let paired = reader
        .session_tools(PROVIDER, &[&thread, other_thread])
        .await
        .unwrap();
    assert_eq!(paired.len(), 2);
    assert_eq!(paired[0].name.as_deref(), Some("exec_command"));
    assert_eq!(paired[0].call_ts_ms, early[1].call_ts_ms);
    assert_eq!(paired[0].result_ts_ms, early[0].result_ts_ms);
    assert_eq!(paired[1], early[1]);
    drop(ingest);
    store.close().await.unwrap();
}

#[tokio::test]
async fn the_limits_fixture_leaves_the_latest_sample_of_each_window() {
    let fixture = case("limits");
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(rollout(&fixture), copy_target(dir.path(), &fixture)).unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(
        Parser,
        dir.path().join("sessions"),
        &store,
        Options::default(),
    );
    let report = ingest.scan().await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(
        store.reader().limit_samples(PROVIDER).await.unwrap(),
        [
            reported(300, 10_000, None, 4),
            reported(10_080, 4_100, Some(WEEK_RESET_MS), 2),
        ]
    );
    assert_eq!(stored_usage(&store).await, []);
    drop(ingest);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_read_that_resumes_after_the_turn_context_keeps_its_model() {
    let fixture = case("two-turns");
    let bytes = std::fs::read(rollout(&fixture)).unwrap();
    let split = bytes
        .split_inclusive(|&b| b == b'\n')
        .take(2)
        .map(<[u8]>::len)
        .sum::<usize>();
    let dir = tempfile::tempdir().unwrap();
    let target = copy_target(dir.path(), &fixture);
    let root = dir.path().join("sessions");
    std::fs::write(&target, &bytes[..split]).unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(Parser, root.clone(), &store, Options::default());
    ingest.register_repos(&roots(&fixture)).await.unwrap();
    let first = ingest.scan().await.unwrap();
    assert!(first.failed.is_empty(), "{:?}", first.failed);
    assert_eq!(first.parsed_bytes, split as u64);
    assert_eq!(stored_usage(&store).await, []);
    drop(ingest);
    store.close().await.unwrap();

    std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .unwrap()
        .write_all(&bytes[split..])
        .unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(Parser, root, &store, Options::default());
    let second = ingest.scan().await.unwrap();
    assert!(second.failed.is_empty(), "{:?}", second.failed);
    assert_eq!(second.restarted, 0);
    let resumed = stored_usage(&store).await;
    drop(ingest);
    store.close().await.unwrap();

    let whole = tempfile::tempdir().unwrap();
    std::fs::write(copy_target(whole.path(), &fixture), bytes).unwrap();
    let store = open(whole.path()).await;
    let ingest = Ingest::new(
        Parser,
        whole.path().join("sessions"),
        &store,
        Options::default(),
    );
    ingest.register_repos(&roots(&fixture)).await.unwrap();
    let report = ingest.scan().await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let once = stored_usage(&store).await;
    assert_eq!(once.len(), 3);
    assert_eq!(resumed, once);
    drop(ingest);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_rollout_read_twice_bills_each_response_once() {
    let fixture = case("two-turns");
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(rollout(&fixture), copy_target(dir.path(), &fixture)).unwrap();
    let store = open(dir.path()).await;
    let ingest = Ingest::new(
        Parser,
        dir.path().join("sessions"),
        &store,
        Options {
            read_limit: 512,
            ..Options::default()
        },
    );
    ingest.register_repos(&roots(&fixture)).await.unwrap();
    let first = ingest.scan().await.unwrap();
    assert!(first.failed.is_empty(), "{:?}", first.failed);
    let before = stored_usage(&store).await;
    assert_eq!(before.len(), 3);

    let again = ingest.reingest().await.unwrap();
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert_eq!(again.restarted, 1);
    assert_eq!(again.parsed_bytes, first.parsed_bytes);
    assert_eq!(stored_usage(&store).await, before);
    drop(ingest);
    store.close().await.unwrap();
}

#[test]
fn an_unknown_record_type_is_skipped_and_counted() {
    let (_, batch) = parse_fixture("two-turns");
    assert_eq!(batch.skipped(), BTreeMap::from([("future_record", 1)]));
    assert_eq!(batch.last_ts_ms, Some(947_808_009_000));
    assert_eq!(
        batch.drift(Parser.usage_type()),
        Drift {
            unknown: 1,
            usage: 3,
            unbilled: 0,
        }
    );
}

#[test]
fn a_turn_context_keeps_fields_that_it_does_not_supply() {
    let meta =
        br#"{"type":"session_meta","payload":{"cwd":"C:\\fixture\\repo-a","model":"ignored"}}"#;
    let model = br#"{"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#;
    let cwd = br#"{"type":"turn_context","payload":{"model":null,"cwd":"C:\\fixture\\repo-b"}}"#;
    let context = Parser.carry(None, meta);
    assert_eq!(
        serde_json::from_str::<Value>(context.as_deref().unwrap()).unwrap(),
        json!({"cwd": REPO_A})
    );
    let context = Parser.carry(context, model);
    assert_eq!(
        serde_json::from_str::<Value>(context.as_deref().unwrap()).unwrap(),
        json!({"cwd": REPO_A, "model": "gpt-6.2-sol"})
    );
    let context = Parser.carry(context, cwd);
    assert_eq!(
        serde_json::from_str::<Value>(context.as_deref().unwrap()).unwrap(),
        json!({"cwd": REPO_B, "model": "gpt-6.2-sol"})
    );
}

#[test]
fn malformed_usage_records_leave_gaps_with_fixed_reasons() {
    let case = case("two-turns");
    let path = rollout(&case);
    let source = source(&path, &case.join("sessions"));
    let malformed = parse_lines(&Parser, &source, 0, b"\n[]\n{\n");
    let gaps: Vec<_> = malformed.gaps().collect();
    assert_eq!(gaps.len(), 3);
    assert!(gaps.iter().all(|gap| gap.reason == "not a JSON object"));

    let bytes = std::fs::read(path).unwrap();
    let line = bytes.split(|&b| b == b'\n').nth(2).unwrap();
    let valid: Value = serde_json::from_slice(line).unwrap();
    let context = r#"{"model":"gpt-6.2-sol"}"#;
    for (pointer, value, reason) in [
        ("/payload", Value::Null, "no string `response_id`"),
        ("/payload/response_id", json!(3), "no string `response_id`"),
        (
            "/payload/usage/output_tokens",
            json!(-1),
            "a count is not an unsigned integer",
        ),
        ("/timestamp", json!("sentinel"), "no RFC 3339 `timestamp`"),
        (
            "/payload/thread_id",
            json!("sentinel"),
            "`thread_id` is not the thread of the file",
        ),
        ("/type", json!(4), "no string `type`"),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        let (outcome, ts_ms) =
            Parser.parse_in(&source, 0, invalid.to_string().as_bytes(), Some(context));
        let Outcome::Gap(gap) = outcome else {
            panic!("expected a gap for {pointer}");
        };
        assert_eq!(gap.reason, reason);
        assert_eq!(ts_ms.is_some(), pointer != "/timestamp");
    }
}
