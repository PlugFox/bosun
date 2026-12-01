//! Hand-computed timing and token figures, and a reflection through the seeded store.

use bosun_core::{Attempt as CoreAttempt, Outcome};
use bosun_store::AttemptRow;

use crate::items::tests::{check_golden, seeded_reflections};
use crate::metrics::tests::{ALPHA, T, TO, closed, inputs, message, repo_ref, scope, tokens};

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
    let table = bosun_core::default_table();
    reflection(
        &inputs(&table, usage, &[], histories, &[]),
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
