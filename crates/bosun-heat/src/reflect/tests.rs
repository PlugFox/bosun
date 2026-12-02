//! Hand-computed timing and token figures, and a reflection through the seeded store.

use bosun_core::{
    Attempt as CoreAttempt, Ctx, Event, Exit, Item, ItemId, Outcome, SpawnMode, step as transition,
};
use bosun_ingest::{Ingest, Options as IngestOptions, codex as codex_ingest};
use bosun_store::{AttemptRow, AttemptTiming, NewItem, Options, RunEnd, RunStart, Store, Write};

use crate::detect::{MIN_PARSER_VERSION, REINGEST_NEEDED};
use crate::items::tests::{check_golden, seeded_reflections};
use crate::metrics::tests::{ALPHA, T, TO, call, closed, inputs, message, repo_ref, scope, tokens};

use super::*;

fn step(name: &str, elapsed_ms: u64) -> StepSum {
    StepSum {
        step: name.to_owned(),
        nested: false,
        spans: 1,
        elapsed_ms,
        git: 0,
    }
}

fn history(id: &str, provider: &str, timing: Option<(u64, Vec<StepSum>)>) -> ItemHistory {
    let mut history = closed(id, ALPHA, provider, Outcome::Pass, T + 1_000, &[]);
    history.attempts.push(AttemptRow {
        attempt: CoreAttempt::new(1, 1),
        snapshot_hash: None,
        snapshot_provider: None,
        head_sha: None,
        started_ms: T,
        ended_ms: Some(T + 1_000),
        refusal: Vec::new(),
        effort: None,
        preset: None,
    });
    if let Some((total_ms, steps)) = timing {
        history.timings.push(AttemptTimingRow {
            attempt: 1,
            total_ms,
            steps,
        });
    }
    history
}

fn reflect_histories(histories: &[ItemHistory], usage: &[UsageRow]) -> Reflect {
    reflect_with_calls(histories, usage, &[])
}

fn reflect_with_calls(histories: &[ItemHistory], usage: &[UsageRow], calls: &[ToolRow]) -> Reflect {
    let table = bosun_core::default_table();
    reflection(
        &inputs(&table, usage, calls, histories, &[]),
        "personal",
        scope(),
        repo_ref,
    )
}

#[test]
fn the_steps_are_ranked_by_their_share_of_the_wall_time() {
    let histories = [
        history(
            "a",
            "claude",
            Some((
                150,
                vec![step("claim", 30), step("session", 100), step("verdict", 20)],
            )),
        ),
        history(
            "b",
            "claude",
            Some((
                150,
                vec![
                    StepSum {
                        spans: 2,
                        git: 4,
                        ..step("claim", 50)
                    },
                    step("session", 75),
                ],
            )),
        ),
        history(
            "c",
            "claude",
            Some((
                200,
                vec![step("claim", 20), step("session", 150), step("verdict", 30)],
            )),
        ),
    ];
    let reflect = reflect_histories(&histories, &[]);
    let group = &reflect.groups[0];
    assert_eq!(group.wall_ms, 500);
    assert_eq!(group.other_ms, 25);
    let ranked: Vec<_> = group
        .steps
        .iter()
        .map(|row| (row.step.as_str(), row.total_ms, row.share_ppm))
        .collect();
    assert_eq!(
        ranked,
        [
            ("session", 325, Some(650_000)),
            ("claim", 100, Some(200_000)),
            ("verdict", 50, Some(100_000)),
        ]
    );
    let session = &group.steps[0];
    assert_eq!(
        (session.median_ms, session.p90_ms, session.max_ms),
        (100, 150, 150)
    );
    assert_eq!((session.item.as_str(), session.attempt), ("c", 1));
    let claim = &group.steps[1];
    assert_eq!((claim.attempts, claim.spans, claim.git), (3, 4, 4));
    let verdict = &group.steps[2];
    assert_eq!(
        (verdict.attempts, verdict.median_ms, verdict.p90_ms),
        (2, 20, 30)
    );
    let slowest: Vec<_> = group
        .slowest
        .iter()
        .map(|row| {
            (
                row.item.as_str(),
                row.wall_ms,
                row.session_ms,
                row.verdict_ms,
            )
        })
        .collect();
    assert_eq!(
        slowest,
        [("c", 200, 150, 30), ("a", 150, 100, 20), ("b", 150, 75, 0)]
    );
}

#[test]
fn a_nested_step_has_no_share_and_is_not_counted_twice() {
    let histories = [history(
        "a",
        "claude",
        Some((
            100,
            vec![
                step("claim", 40),
                StepSum {
                    nested: true,
                    ..step("base verdict", 15)
                },
                step("session", 50),
            ],
        )),
    )];
    let reflect = reflect_histories(&histories, &[]);
    let group = &reflect.groups[0];
    assert_eq!(group.other_ms, 10);
    assert_eq!(group.steps[2].step, "base verdict");
    assert_eq!(group.steps[2].share_ppm, None);
    let covered: u64 = group.steps.iter().filter_map(|row| row.share_ppm).sum();
    assert_eq!(covered + ppm(group.other_ms, group.wall_ms), 1_000_000);
}

#[test]
fn the_time_parked_is_outside_the_wall_time() {
    let histories = [history(
        "a",
        "claude",
        Some((
            500,
            vec![
                step("session", 80),
                step("parked", 400),
                StepSum {
                    nested: true,
                    ..step("parked", 10)
                },
            ],
        )),
    )];
    let reflect = reflect_histories(&histories, &[]);
    let group = &reflect.groups[0];
    assert_eq!(
        (group.wall_ms, group.parked_ms, group.other_ms),
        (100, 400, 20)
    );
    assert_eq!(group.steps.len(), 1);
    assert_eq!(
        (group.steps[0].step.as_str(), group.steps[0].share_ppm),
        ("session", Some(800_000))
    );
    assert_eq!(group.slowest[0].wall_ms, 100);
}

#[test]
fn an_attempt_without_a_timing_is_counted_and_not_timed() {
    let histories = [
        history("a", "claude", Some((100, vec![step("session", 80)]))),
        history("b", "claude", None),
    ];
    let reflect = reflect_histories(&histories, &[]);
    let group = &reflect.groups[0];
    assert_eq!(
        (group.items, group.attempts, group.timed_attempts),
        (2, 2, 1)
    );
    assert_eq!(group.wall_ms, 100);
    assert_eq!(group.slowest.len(), 1);
    assert_eq!(group.slowest[0].item, "a");
}

#[test]
fn a_provider_without_messages_has_no_token_figures() {
    let mut histories = vec![history("a", "claude", Some((100, vec![])))];
    histories[0].runs[0].provider_session = Some("provider-session".to_owned());
    let usage = [message(
        "claude",
        "provider-session",
        Some("subagent"),
        "run",
        None,
        TO + 1,
        tokens(10, 0, 0, 2),
    )];
    let first = reflect_histories(&histories, &usage);
    let mut second = history("b", "codex", Some((200, vec![])));
    second.runs[0].session_key = "provider-session".to_owned();
    histories.push(second);
    let both = reflect_histories(&histories, &usage);
    assert_eq!(both.groups.len(), 2);
    assert_eq!(both.groups[0], first.groups[0]);
    assert_eq!(both.groups[0].tokens.as_ref().unwrap().eqv, 20);
    assert_eq!(both.groups[0].slowest[0].eqv, Some(20));
    let unknown = &both.groups[1];
    assert_eq!((unknown.provider.as_str(), unknown.attempts), ("codex", 1));
    assert_eq!(unknown.session, None);
    assert_eq!(
        unknown.session_reason.as_deref(),
        Some("no measured Codex session time")
    );
    assert_eq!(unknown.tokens, None);
    assert_eq!(unknown.slowest[0].eqv, None);
}

#[test]
fn the_token_categories_sum_to_the_eqv_and_are_ranked() {
    let mut histories = [history("a", "claude", Some((100, vec![])))];
    let mut resume = histories[0].runs[0].clone();
    resume.spawn = 2;
    histories[0].runs.push(resume);
    let usage = [message(
        "claude",
        "a-session",
        None,
        "run",
        Some(ALPHA),
        T,
        bosun_core::Tokens {
            cache_write_1h: 1,
            ..tokens(5, 1, 15, 2)
        },
    )];
    let reflect = reflect_histories(&histories, &usage);
    let token_figures = reflect.groups[0].tokens.as_ref().unwrap();
    assert_eq!(token_figures.eqv, 19);
    assert_eq!(token_figures.eqv_per_attempt_median, 19);
    assert_eq!(token_figures.eqv_per_commit, None);
    assert_eq!(token_figures.cache_read_share_ppm, 681_818);
    let categories: Vec<_> = token_figures
        .by_category
        .iter()
        .map(|row| (row.category.as_str(), row.tokens, row.eqv, row.share_ppm))
        .collect();
    assert_eq!(
        categories,
        [
            ("output", 2, 10, 526_315),
            ("input", 5, 5, 263_157),
            ("cache_write", 2, 3, 157_894),
            ("cache_read", 15, 1, 52_631),
        ]
    );
    assert_eq!(
        categories.iter().map(|row| row.2).sum::<u64>(),
        token_figures.eqv
    );
}

fn session_history(id: &str, elapsed_ms: u64) -> ItemHistory {
    history(
        id,
        "claude",
        Some((elapsed_ms, vec![step("session", elapsed_ms)])),
    )
}

fn session_message(session: &str, offset_ms: i64) -> UsageRow {
    message(
        "claude",
        session,
        None,
        "run",
        Some(ALPHA),
        T + offset_ms,
        tokens(0, 0, 0, 0),
    )
}

fn tool(message: &UsageRow, name: &str, head: Option<&str>, ms: Option<i64>) -> ToolRow {
    let mut call = call(&message.provider, &message.message, name, 0, false, &[]);
    call.target = head.map(str::to_owned);
    call.call_ts_ms = Some(message.ts_ms);
    call.result_ts_ms = ms.map(|ms| message.ts_ms + ms);
    call
}

#[test]
fn the_commands_are_ranked_by_the_time_the_session_waited_for_them() {
    let histories = [session_history("a", 40_000), session_history("b", 10_000)];
    let usage = [
        session_message("a-session", 0),
        session_message("a-session", 20_000),
        session_message("b-session", 0),
    ];
    let calls = [
        tool(&usage[0], "Read", None, Some(10_000)),
        tool(&usage[1], "Bash", Some("cargo"), Some(20_000)),
        tool(&usage[2], "Bash", Some("cargo"), Some(5_000)),
    ];
    let reflect = reflect_with_calls(&histories, &usage, &calls);
    let group = &reflect.groups[0];
    assert_eq!(group.session_reason, None);
    let session = group.session.as_ref().unwrap();
    assert_eq!(session.session_ms, 50_000);
    assert_eq!(session.tools_ms, 35_000);
    assert_eq!(
        session.commands,
        [
            ReflectCommand {
                subject: "Bash cargo".to_owned(),
                calls: 2,
                sessions: 2,
                wall_ms: 25_000,
                share_ppm: 500_000,
                p90_ms: 20_000,
                max_ms: 20_000,
            },
            ReflectCommand {
                subject: "Read".to_owned(),
                calls: 1,
                sessions: 1,
                wall_ms: 10_000,
                share_ppm: 200_000,
                p90_ms: 10_000,
                max_ms: 10_000,
            },
        ]
    );
}

#[test]
fn calls_running_at_once_are_counted_once_in_the_tools_time() {
    let histories = [session_history("a", 30_000)];
    let usage = [
        session_message("a-session", 0),
        session_message("a-session", 4_000),
    ];
    let calls = [
        tool(&usage[0], "Bash", Some("cargo"), Some(10_000)),
        tool(&usage[1], "Read", None, Some(10_000)),
    ];
    let reflect = reflect_with_calls(&histories, &usage, &calls);
    let session = reflect.groups[0].session.as_ref().unwrap();
    assert_eq!(session.tools_ms, 14_000);
    assert_eq!(session.commands.len(), 2);
    assert!(
        session
            .commands
            .iter()
            .all(|command| command.wall_ms == 10_000)
    );
}

const CODEX_THREAD: &str = "00000000-0000-4000-8000-017100000000";
const CODEX_START: i64 = 948_067_200_000;

async fn seed_codex_attempt(store: &Store) {
    let item = ItemId::new("local:alpha#1");
    let claim = transition(
        &Item::new(item.clone()),
        &Event::Claim,
        &Ctx::at(CODEX_START),
    )
    .unwrap();
    let running = transition(&claim.item, &Event::ClaimConfirmed, &Ctx::at(CODEX_START)).unwrap();
    store
        .writer()
        .write(vec![
            Write::Item(NewItem {
                item: item.clone(),
                name: "alpha".to_owned(),
                repo: ALPHA.to_owned(),
                card_key: None,
                at_ms: CODEX_START,
            }),
            Write::Transition {
                stepped: claim,
                at_ms: CODEX_START,
            },
            Write::Transition {
                stepped: running,
                at_ms: CODEX_START,
            },
            Write::Run(RunStart {
                item: item.clone(),
                attempt: 1,
                spawn: 1,
                mode: SpawnMode::Fresh,
                provider: "codex".to_owned(),
                session_key: "bosun-session".to_owned(),
                started_ms: CODEX_START + 3_000,
                start_sha: None,
                effort: None,
                preset: None,
            }),
            Write::RunProviderSession {
                item: item.clone(),
                attempt: 1,
                spawn: 1,
                provider_session: CODEX_THREAD.to_owned(),
            },
            Write::RunEnded(RunEnd {
                item: item.clone(),
                attempt: 1,
                spawn: 1,
                exit: Exit::Ok,
                head_sha: None,
                ended_ms: CODEX_START + 22_000,
                background_out: None,
                reason: None,
                resume_note: None,
            }),
            Write::AttemptTiming(AttemptTiming {
                item,
                attempt: 1,
                total_ms: 24_000,
                steps: vec![step("session", 19_000)],
                at_ms: CODEX_START + 24_000,
            }),
        ])
        .await
        .unwrap();
}

#[tokio::test]
async fn reflect_codex_tool_wait_does_not_double_count() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sessions");
    let date = root.join("2000/01/17");
    std::fs::create_dir_all(&date).unwrap();
    std::fs::write(
        date.join(format!("rollout-2000-01-17T00-00-00-{CODEX_THREAD}.jsonl")),
        include_bytes!(concat!(
            "../../../../fixtures/codex/tool-wait/sessions/2000/01/17/",
            "rollout-2000-01-17T00-00-00-00000000-0000-4000-8000-017100000000.jsonl"
        )),
    )
    .unwrap();
    let store = Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap();
    seed_codex_attempt(&store).await;
    let scope = Scope {
        from_ms: CODEX_START,
        to_ms: CODEX_START + 1,
        repo: None,
    };
    let old = reflect(store.reader(), "personal", scope, repo_ref)
        .await
        .unwrap();
    assert!(old.groups[0].session.is_none());
    assert!(
        old.groups[0]
            .session_reason
            .as_deref()
            .unwrap()
            .contains("bosun reingest")
    );
    assert!(old.groups[0].tool_gaps.is_none());

    let ingest = Ingest::new(codex_ingest::Parser, root, &store, IngestOptions::default());
    assert_eq!(ingest.scan().await.unwrap().failed, []);
    let before = reflect(store.reader(), "personal", scope, repo_ref)
        .await
        .unwrap();
    let group = &before.groups[0];
    let session = group.session.as_ref().unwrap();
    // The run starts at 03s. The waits are [03s, 20s] and [05s, 09s].
    assert_eq!(
        (session.session_ms, session.tools_ms, session.model_ms),
        (19_000, 17_000, 2_000)
    );
    assert_eq!(
        group.tool_gaps,
        Some(bosun_api::ReflectToolGaps {
            missing_results: 1,
            unattributable: 2,
        })
    );
    assert_eq!(session.untimed_calls, 3);
    let commands: Vec<_> = session
        .commands
        .iter()
        .map(|command| (command.subject.as_str(), command.calls, command.wall_ms))
        .collect();
    assert_eq!(
        commands,
        [
            ("exec_command cargo", 1, 17_000),
            ("exec_command rg", 1, 4_000)
        ]
    );
    let report = serde_json::to_string(&before).unwrap();
    assert!(!report.contains("SYNTHETIC_ARGUMENT_SENTINEL"));
    assert!(!report.contains("SYNTHETIC_OUTPUT_SENTINEL"));
    assert!(!report.contains("/fixture/private-bin"));

    assert_eq!(ingest.reingest().await.unwrap().failed, []);
    let after = reflect(store.reader(), "personal", scope, repo_ref)
        .await
        .unwrap();
    assert_eq!(after, before);
    drop(ingest);
    store.close().await.unwrap();
}

fn codex_history(id: &str, session_ms: u64) -> ItemHistory {
    let mut history = history(
        id,
        "codex",
        Some((session_ms, vec![step("session", session_ms)])),
    );
    history.runs[0].started_ms = T + 5_000;
    history.runs[0].ended_ms = Some(T + 15_000);
    history
}

#[test]
fn reflect_codex_tool_wait_without_a_measured_pair_is_unavailable() {
    let history = codex_history("a", 10_000);
    let usage = [message(
        "codex",
        "a-session",
        None,
        "run",
        Some(ALPHA),
        T,
        tokens(5, 0, 0, 2),
    )];
    let table = bosun_core::default_table();
    let inputs = inputs(&table, &usage, &[], std::slice::from_ref(&history), &[]);
    let old = reflection_with_session_tools(&inputs, &[], "personal", scope(), repo_ref);
    assert!(old.groups[0].session.is_none());
    assert!(old.groups[0].tokens.is_some());
    assert!(old.groups[0].tool_gaps.is_none());
    let untimed = SessionToolRow {
        session: "a-session".to_owned(),
        call_id: "call_unstamped".to_owned(),
        name: Some("apply_patch".to_owned()),
        head: None,
        call_ts_ms: Some(T + 6_000),
        result_ts_ms: None,
        result_seen: true,
    };
    let result = reflection_with_session_tools(&inputs, &[untimed], "personal", scope(), repo_ref);
    let group = &result.groups[0];
    assert!(group.session.is_none());
    assert!(
        group
            .session_reason
            .as_deref()
            .unwrap()
            .contains("no Codex tool pairs")
    );
    assert_eq!(group.tool_gaps.as_ref().unwrap().unattributable, 1);
    assert!(group.tokens.is_some());
}

#[test]
fn reflect_codex_tool_wait_is_clipped_to_the_run_and_capped_per_attempt() {
    let histories = [codex_history("a", 8_000), codex_history("b", 20_000)];
    let table = bosun_core::default_table();
    let inputs = inputs(&table, &[], &[], &histories, &[]);
    let call = SessionToolRow {
        session: "a-session".to_owned(),
        call_id: "call_clipped".to_owned(),
        name: Some("exec_command".to_owned()),
        head: Some("cargo".to_owned()),
        call_ts_ms: Some(T),
        result_ts_ms: Some(T + 20_000),
        result_seen: true,
    };
    let result = reflection_with_session_tools(&inputs, &[call], "personal", scope(), repo_ref);
    let session = result.groups[0].session.as_ref().unwrap();
    assert_eq!(
        (session.session_ms, session.tools_ms, session.model_ms),
        (28_000, 8_000, 20_000)
    );
    assert_eq!(session.commands[0].wall_ms, 10_000);
}

#[test]
fn the_models_time_is_what_no_tool_call_covers() {
    let histories = [
        session_history("a", 20_000),
        history("b", "claude", Some((20_000, vec![step("verdict", 20_000)]))),
    ];
    let usage = [
        session_message("a-session", 0),
        session_message("a-session", 7_000),
        session_message("b-session", 0),
        session_message("another-session", 0),
    ];
    let mut calls = [
        tool(&usage[0], "Bash", Some("cargo"), Some(5_000)),
        tool(&usage[1], "Bash", Some("cargo"), None),
        tool(&usage[2], "Read", None, Some(15_000)),
        tool(&usage[3], "Read", None, Some(12_000)),
        tool(
            &session_message("a-session", 8_000),
            "Read",
            None,
            Some(30_000),
        ),
    ];
    calls[2].parser_version = MIN_PARSER_VERSION - 1;
    let reflect = reflect_with_calls(&histories, &usage, &calls);
    let session = reflect.groups[0].session.as_ref().unwrap();
    assert_eq!(session.session_ms, 20_000);
    assert_eq!(session.tools_ms, 5_000);
    assert_eq!(session.model_ms, 15_000);
    assert_eq!(session.untimed_calls, 1);
    assert_eq!(session.commands.len(), 1);
    assert_eq!(session.commands[0].calls, 2);
    assert_eq!(session.commands[0].sessions, 1);
    assert_eq!(session.commands[0].p90_ms, 5_000);
}

#[test]
fn a_subagents_run_is_not_a_command() {
    let histories = [session_history("a", 90_000)];
    let usage = [
        session_message("a-session", 0),
        session_message("a-session", 4_000),
    ];
    let calls = [
        tool(&usage[0], "Task", None, Some(60_000)),
        tool(&usage[1], "Agent", None, Some(10_000)),
    ];
    let reflect = reflect_with_calls(&histories, &usage, &calls);
    let session = reflect.groups[0].session.as_ref().unwrap();
    assert_eq!(session.commands, []);
    assert_eq!(session.tools_ms, 0);
    assert_eq!(session.subagent_ms, 60_000);
    assert_eq!(session.model_ms, 90_000);
}

#[test]
fn messages_of_an_older_parser_give_no_session_figures() {
    let histories = [session_history("a", 12_000)];
    let usage = [session_message("a-session", 0)];
    let mut calls = [tool(&usage[0], "Bash", Some("cargo"), Some(10_000))];
    let current = reflect_with_calls(&histories, &usage, &calls);
    calls[0].parser_version = MIN_PARSER_VERSION - 1;
    let old = reflect_with_calls(&histories, &usage, &calls);
    let group = &old.groups[0];
    assert_eq!(group.session, None);
    assert_eq!(group.session_reason.as_deref(), Some(REINGEST_NEEDED));
    assert_eq!(group.steps, current.groups[0].steps);
}

#[test]
fn the_first_fifteen_commands_keep_their_durations_when_the_session_time_is_bounded() {
    let histories = [session_history("a", 100)];
    let usage = [session_message("a-session", 0)];
    let calls: Vec<_> = (0..17)
        .rev()
        .map(|index| tool(&usage[0], &format!("Tool{index:02}"), None, Some(200)))
        .collect();
    let reflect = reflect_with_calls(&histories, &usage, &calls);
    let session = reflect.groups[0].session.as_ref().unwrap();
    assert_eq!(session.tools_ms, 100);
    assert_eq!(session.model_ms, 0);
    assert_eq!(session.more_commands, 2);
    assert_eq!(session.commands.len(), 15);
    assert_eq!(session.commands[0].subject, "Tool00");
    assert_eq!(session.commands[14].subject, "Tool14");
    assert_eq!(session.commands[0].wall_ms, 200);
    assert_eq!(session.commands[0].share_ppm, 2_000_000);
}

#[tokio::test]
async fn the_seeded_reflection_matches_the_golden_file() {
    let (full, narrow) = seeded_reflections().await;
    check_golden(
        "reflect.json",
        &(serde_json::to_string_pretty(&full).unwrap() + "\n"),
    );
    assert_eq!(narrow.repo.as_ref().unwrap().path, "/fixture/repo-a");
    assert_eq!(narrow.groups.len(), 1);
    let group = &narrow.groups[0];
    assert_eq!(
        (group.items, group.attempts, group.timed_attempts),
        (1, 1, 1)
    );
    let session = group.session.as_ref().unwrap();
    assert_eq!(session.tools_ms, 5_000, "calls after the range still count");
    assert_eq!(session.subagent_ms, 6_000);
    assert_eq!(session.commands[0].subject, "Bash cargo");
    let eqv = group.slowest[0].eqv.unwrap();
    let token_figures = group.tokens.as_ref().unwrap();
    assert!(eqv > 0, "messages after the range still count");
    assert_eq!(token_figures.eqv, eqv);
    assert_eq!(
        token_figures.eqv_per_commit,
        Some(eqv / 3),
        "linked commits count even after the range or before their metadata is scanned"
    );
}
