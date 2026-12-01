use super::*;
use crate::{Options, Store, Write};

const T: i64 = 1_700_000_000_000;
const HOUR_MS: i64 = 60 * 60 * 1000;

fn window(kind: &str, start_ms: i64, reset_ms: i64) -> LimitWindow {
    LimitWindow {
        provider: "claude".to_owned(),
        kind: kind.to_owned(),
        start_ms,
        reset_ms,
        source: WindowSource::Reported,
    }
}

/// #10: a window is one row per provider, kind and reset that keeps its first sighting
/// (`mutant_store_window_keeps_last_sighting`: the later one) and stays `reported` when seen
/// as `inferred`; the windows read are those that reset after the time asked, in reset order
/// (`mutant_store_windows_unfiltered`: all of them); a kind is stored cut to 64 characters, an
/// empty one as `other`.
#[tokio::test]
async fn a_window_is_stored_once_per_reset_with_its_first_sighting() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let reader = store.reader();
    let writer = store.writer();
    assert_eq!(reader.limit_windows(0).await.unwrap(), []);
    let r = T + 5 * HOUR_MS;
    let r2 = T + 7 * 24 * HOUR_MS;
    for start in [T + 10, T, T + 20] {
        writer
            .write(vec![Write::LimitWindow(window("five_hour", start, r))])
            .await
            .unwrap();
    }
    writer
        .write(vec![Write::LimitWindow(window("seven_day", T, r2))])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r - 1).await.unwrap(),
        [window("five_hour", T, r), window("seven_day", T, r2)]
    );
    assert_eq!(
        reader.limit_windows(r).await.unwrap(),
        [window("seven_day", T, r2)]
    );

    let mut inferred = window("seven_day", T, r2);
    inferred.source = WindowSource::Inferred;
    writer
        .write(vec![Write::LimitWindow(inferred)])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r).await.unwrap(),
        [window("seven_day", T, r2)]
    );

    let r3 = r2 + HOUR_MS;
    writer
        .write(vec![
            Write::LimitWindow(window(&"k".repeat(100), T, r3)),
            Write::LimitWindow(window("", T, r3)),
        ])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_windows(r2).await.unwrap(),
        [window(&"k".repeat(64), T, r3), window("other", T, r3)]
    );
}

fn sample(used_bp: u32, observed_ms: i64) -> LimitSample {
    LimitSample {
        provider: "codex".to_owned(),
        bucket: "codex".to_owned(),
        window_minutes: 300,
        used_bp,
        reset_ms: Some(T + 5 * HOUR_MS),
        observed_ms,
    }
}

#[tokio::test]
async fn the_latest_sample_of_a_window_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let reader = store.reader();
    let writer = store.writer();
    assert_eq!(reader.limit_samples("codex").await.unwrap(), []);

    let newest = sample(1_500, T + 20);
    for sample in [sample(1_000, T), newest.clone(), sample(1_250, T + 10)] {
        writer
            .write(vec![Write::LimitSample(sample)])
            .await
            .unwrap();
    }
    let week = LimitSample {
        window_minutes: 10_080,
        ..sample(4_100, T)
    };
    let other_bucket = LimitSample {
        bucket: "codex_other".to_owned(),
        ..sample(3_000, T)
    };
    let other_provider = LimitSample {
        provider: "synthetic".to_owned(),
        ..sample(5_000, T)
    };
    writer
        .write(vec![
            Write::LimitSample(other_bucket.clone()),
            Write::LimitSample(week.clone()),
            Write::LimitSample(other_provider.clone()),
        ])
        .await
        .unwrap();
    assert_eq!(
        reader.limit_samples("codex").await.unwrap(),
        [newest, week, other_bucket]
    );
    assert_eq!(
        reader.limit_samples("synthetic").await.unwrap(),
        [other_provider]
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_reingest_of_old_rollouts_does_not_turn_a_sample_back() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bosun.db");
    let store = Store::open(&db, Options::default()).await.unwrap();
    let old_rollout = vec![
        Write::LimitSample(sample(1_000, T)),
        Write::LimitSample(sample(1_250, T + 1)),
    ];
    let newest = LimitSample {
        reset_ms: None,
        ..sample(10_000, T + 2)
    };
    let writer = store.writer();
    writer.write(old_rollout.clone()).await.unwrap();
    writer
        .write(vec![Write::LimitSample(newest.clone())])
        .await
        .unwrap();
    store.close().await.unwrap();

    let store = Store::open(&db, Options::default()).await.unwrap();
    let writer = store.writer();
    writer.write(old_rollout).await.unwrap();
    // An equal timestamp keeps the stored sample, even if the replay differs.
    writer
        .write(vec![Write::LimitSample(sample(1_500, T + 2))])
        .await
        .unwrap();
    assert_eq!(
        store.reader().limit_samples("codex").await.unwrap(),
        [newest]
    );
    store.close().await.unwrap();
}

/// A message `id` of `provider` at `ts_ms` in session `session` (sub-agent `agent`), with
/// `input` tokens of the reference model: `input` eqv.
fn message(
    provider: &str,
    id: &str,
    session: &str,
    agent: Option<&str>,
    ts_ms: i64,
    input: u64,
) -> Vec<Write> {
    let file = format!("file-{id}");
    vec![
        Write::SourceFile(crate::SourceFile {
            provider: provider.to_owned(),
            file_key: file.clone(),
            path: format!("projects/p/{file}.jsonl"),
            size: 100,
            parsed_offset: 100,
            parser_version: 1,
            last_line_hash: None,
            parsed_lines: Some(1),
            unknown_lines: Some(0),
            usage_lines: Some(0),
            unbilled_lines: Some(0),
            last_ts_ms: None,
            context: None,
        }),
        Write::Message {
            message: bosun_core::Message {
                provider: provider.to_owned(),
                id: id.to_owned(),
                origin: bosun_core::Origin {
                    ts_ms,
                    file,
                    window: bosun_core::WindowKey {
                        session_id: session.to_owned(),
                        agent_id: agent.map(str::to_owned),
                    },
                },
                model: bosun_core::DEFAULT_REFERENCE_MODEL.to_owned(),
                cwd: "/synthetic/repo".to_owned(),
                usage: bosun_core::Usage {
                    tokens: Tokens {
                        input,
                        ..Tokens::default()
                    },
                    raw: serde_json::json!({}),
                },
                tool_calls: std::collections::BTreeMap::new(),
            },
            parser_version: 1,
        },
    ]
}

/// #10: the spend of a span is one provider's messages in it, split by the kind of their
/// session's root: a sub-agent window counts as its run session
/// (`mutant_store_spend_kind_ignored`: everything is interactive).
#[tokio::test]
async fn the_spend_of_a_span_splits_run_and_interactive_sessions_of_one_provider() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    let reader = store.reader();
    let mut writes = vec![Write::Session {
        provider: "claude".to_owned(),
        meta: bosun_core::WindowMeta {
            window: bosun_core::ContextWindow {
                key: bosun_core::WindowKey {
                    session_id: "r".to_owned(),
                    agent_id: None,
                },
                parent: None,
                kind: bosun_core::WindowKind::Run,
            },
            agent_type: None,
            spawn_depth: None,
            spawned_by: None,
        },
    }];
    writes.extend(message("claude", "m1", "r", None, T, 100));
    writes.extend(message("claude", "m2", "r", Some("agent-1"), T + 1, 20));
    writes.extend(message("claude", "m3", "i", None, T + 2, 7));
    writes.extend(message("codex", "m4", "x", None, T + 2, 1000));
    writes.extend(message("claude", "m5", "r", None, T + 10, 5000));
    store.writer().write(writes).await.unwrap();

    let eqv = |spend: Spend| {
        (
            spend.run.tokens(),
            spend.interactive.tokens(),
            spend.messages,
        )
    };
    let day = reader.spend("claude", T, T + 10).await.unwrap();
    assert_eq!(eqv(day), (120.0, 7.0, 3));
    let longer = reader.spend("claude", T, T + 11).await.unwrap();
    assert_eq!(eqv(longer), (5120.0, 7.0, 4));
    let codex = reader.spend("codex", T, T + 10).await.unwrap();
    assert_eq!(eqv(codex), (0.0, 1000.0, 1));
    let empty = reader.spend("claude", T, T).await.unwrap();
    assert_eq!(eqv(empty), (0.0, 0.0, 0));
}
