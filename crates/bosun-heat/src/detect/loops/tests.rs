//! The loop detectors over synthetic item histories built in memory (the builders of
//! `metrics::tests`), in `/fixture/demo` over a 14-day window, without a store and without a
//! message: the run sessions are 0, so only closed items and timed attempts make a sample.

use bosun_core::{Attempt, AttemptState, Outcome, RunResult};
use bosun_store::{
    AttemptRow, AttemptTimingRow, DenialRow, DenialSource, ItemHistory, StepSum, VerdictRow, Write,
};

use crate::detect::{
    BUDGET_STOPS, DENIED_TARGET_ACROSS_ITEMS, Detection, Detector, Evidence,
    FLAKY_TEST_ACROSS_ATTEMPTS, FLAKY_TESTS_IN_ONE_MODULE, Finding, ITEMS_WITH_FAILED_ATTEMPTS,
    SLOW_STEP, SLOW_VERDICT, StepAttempt, StepEvidence, Thresholds, detect, value_of,
};
use crate::exact::Scope;
use crate::metrics::tests::{T, closed, inputs, transition};

const DAY: i64 = 86_400_000;
const REPO: &str = "/fixture/demo";

fn scope() -> Scope<'static> {
    Scope {
        from_ms: T,
        to_ms: T + 14 * DAY,
        repo: Some(REPO),
    }
}

fn id(n: u32) -> String {
    format!("local:demo#{n}")
}

/// The items `local:demo#1` to `#count` of `claude`, each closed in the window.
fn items(count: u32) -> Vec<ItemHistory> {
    (1..=count)
        .map(|n| {
            let done = T + DAY + i64::from(n);
            closed(&id(n), REPO, "claude", Outcome::Pass, done, &[])
        })
        .collect()
}

/// The item `local:demo#n` of `items`.
fn item(items: &mut [ItemHistory], n: u32) -> &mut ItemHistory {
    let id = id(n);
    items.iter_mut().find(|h| h.item.item.id.0 == id).unwrap()
}

/// A session of the attempt `attempt` of `local:demo#n` at `started_ms`, unless it has one.
fn attempt_at(items: &mut [ItemHistory], n: u32, attempt: u32, started_ms: i64) {
    let history = item(items, n);
    if history.runs.iter().any(|r| r.attempt == attempt) {
        return;
    }
    let mut run = history.runs[0].clone();
    run.attempt = attempt;
    run.spawn = u32::try_from(history.runs.len()).unwrap() + 1;
    run.started_ms = started_ms;
    history.runs.push(run);
}

/// `tests` flaky in the attempt `attempt` of `local:demo#n`, an attempt of the window unless it
/// has a session already.
fn flaky(items: &mut [ItemHistory], n: u32, attempt: u32, tests: &[&str]) {
    attempt_at(items, n, attempt, T + DAY);
    let history = item(items, n);
    history
        .flaky_tests
        .extend(tests.iter().map(|t| (attempt, (*t).to_owned())));
}

fn deny(items: &mut [ItemHistory], n: u32, source: DenialSource, target: &str, times: u32) {
    let history = item(items, n);
    for _ in 0..times {
        let seq = u32::try_from(history.denials.len()).unwrap();
        history.denials.push(DenialRow {
            attempt: 1,
            spawn: 1,
            seq,
            source,
            tool: "Bash".to_owned(),
            target: Some(target.to_owned()),
            reason: None,
        });
    }
}

fn verdict(items: &mut [ItemHistory], n: u32, command: &str, duration_ms: u64, result: RunResult) {
    let history = item(items, n);
    let run = u32::try_from(history.verdicts.len()).unwrap() + 1;
    history.verdicts.push(VerdictRow {
        attempt: 1,
        run,
        command: command.to_owned(),
        started_ms: T + DAY,
        ended_ms: Some(T + DAY + i64::try_from(duration_ms).unwrap()),
        result: Some(result),
        exit_code: None,
        duration_ms: Some(duration_ms),
        verdict_line: None,
        tail: None,
    });
}

fn timing(attempt: u32, total_ms: u64, steps: &[(&str, bool, u64)]) -> AttemptTimingRow {
    AttemptTimingRow {
        attempt,
        total_ms,
        steps: steps
            .iter()
            .map(|&(name, nested, elapsed_ms)| StepSum {
                step: name.to_owned(),
                nested,
                elapsed_ms,
                spans: 2,
                git: 0,
            })
            .collect(),
    }
}

/// An arrow of `local:demo#n` to `needs_you` for its budget, in the window (it was resumed and
/// closed since).
fn budget_stop(items: &mut [ItemHistory], n: u32) {
    let id = id(n);
    let history = item(items, n);
    let seq = u32::try_from(history.transitions.len()).unwrap() + 1;
    history.transitions.push(transition(
        &id,
        seq,
        "running",
        "needs_you",
        Some("budget"),
        T + 2 * DAY,
    ));
}

/// The attempt `attempt` of `local:demo#n` ended in `state` (refused with `refusal`, if any),
/// an attempt of the window with a session of it.
fn attempt_ended(
    items: &mut [ItemHistory],
    n: u32,
    attempt: u32,
    state: AttemptState,
    refusal: Option<&str>,
) {
    attempt_at(items, n, attempt, T + DAY);
    let history = item(items, n);
    let mut row = Attempt::new(attempt, attempt);
    row.state = state;
    history.attempts.push(AttemptRow {
        attempt: row,
        snapshot_hash: None,
        snapshot_provider: None,
        head_sha: None,
        started_ms: T + DAY,
        ended_ms: Some(T + DAY + 1),
        refusal: refusal.into_iter().map(str::to_owned).collect(),
        effort: None,
        preset: None,
    });
}

fn run(histories: &[ItemHistory]) -> Detection {
    let table = bosun_core::default_table();
    let inputs = inputs(&table, &[], &[], histories, &[]);
    detect(&inputs, scope(), &Thresholds::default())
}

fn of(detection: &Detection, detector: Detector) -> Vec<&Finding> {
    detection
        .findings
        .iter()
        .filter(|f| f.detector == detector)
        .collect()
}

#[test]
fn the_same_test_flaky_in_two_attempts_names_the_test() {
    let mut scene = items(5);
    flaky(&mut scene, 1, 1, &["store::tests::shared_flag"]);
    flaky(&mut scene, 3, 2, &["store::tests::shared_flag"]);
    flaky(&mut scene, 2, 1, &["net::tests::other"]);
    let detection = run(&scene);
    let found = of(&detection, FLAKY_TEST_ACROSS_ATTEMPTS);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(finding.subject_kind, "test");
    assert_eq!(finding.subject, "store::tests::shared_flag");
    assert_eq!(finding.value, 2);
    assert_eq!((finding.threshold, finding.target), (2, 0));
    assert_eq!((finding.sample, finding.sample_unit), (5, "closed_item"));
    assert_eq!(finding.detector.remedy, "shared_test_state");
    assert_eq!(finding.impact_bytes, 0);
    assert_eq!(finding.impact_eqv_estimate, None);
    let lines = finding.evidence.lines().join("\n");
    assert!(lines.contains("local:demo#1 attempt 1"), "{lines}");
    assert!(lines.contains("local:demo#3 attempt 2"), "{lines}");
    assert!(
        !detection
            .findings
            .iter()
            .any(|f| f.subject.contains("other")),
        "{:#?}",
        detection.findings
    );

    // Four closed items and no run session: below the minimum sample.
    scene.retain(|h| h.item.item.id.0 != id(5));
    let detection = run(&scene);
    assert!(detection.findings.is_empty(), "{:#?}", detection.findings);
    let silent = detection
        .insufficient
        .iter()
        .find(|i| i.detector == FLAKY_TEST_ACROSS_ATTEMPTS.id)
        .expect("F1 is insufficient");
    assert_eq!((silent.closed_items, silent.run_sessions), (4, 0));
}

#[test]
fn three_flaky_tests_under_one_module_in_one_attempt_fire_once() {
    let three = ["world::tests::a", "world::tests::b", "world::tests::c"];
    let mut scene = items(5);
    flaky(&mut scene, 1, 1, &three);
    flaky(&mut scene, 2, 2, &three);
    let detection = run(&scene);
    let found = of(&detection, FLAKY_TESTS_IN_ONE_MODULE);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(finding.subject_kind, "test");
    assert_eq!(finding.subject, "world::tests::");
    assert_eq!(finding.value, 3);
    assert_eq!((finding.threshold, finding.target), (3, 1));
    assert_eq!(finding.detector.remedy, "shared_test_state");
    let Evidence::Tests(evidence) = &finding.evidence else {
        panic!("{:?}", finding.evidence);
    };
    assert_eq!(evidence.grouping, Some("module_prefix"));
    assert_eq!(evidence.attempts_total, 2);
    let lines = finding.evidence.lines();
    assert!(lines[0].starts_with("grouping: module_prefix"), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("world::tests::c")),
        "{lines:?}"
    );

    // Two tests under one prefix: nothing.
    let mut scene = items(5);
    flaky(&mut scene, 1, 1, &three[..2]);
    let detection = run(&scene);
    assert!(
        of(&detection, FLAKY_TESTS_IN_ONE_MODULE).is_empty(),
        "{:#?}",
        detection.findings
    );
}

#[test]
fn a_target_denied_across_items_fires_with_its_redacted_target() {
    let token = format!("ghp_{}", "a".repeat(36));
    let target = format!("deploy --token={token}");
    let mut scene = items(5);
    deny(&mut scene, 1, DenialSource::Permission, &target, 3);
    deny(&mut scene, 2, DenialSource::Permission, &target, 3);
    deny(&mut scene, 3, DenialSource::Hook, "rm -rf build", 3);
    deny(&mut scene, 4, DenialSource::Hook, "rm -rf build", 3);
    let detection = run(&scene);
    let found = of(&detection, DENIED_TARGET_ACROSS_ITEMS);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(finding.subject_kind, "tool_target");
    assert!(
        finding.subject.starts_with("Bash deploy"),
        "{}",
        finding.subject
    );
    assert!(
        finding.subject.contains("[redacted]"),
        "{}",
        finding.subject
    );
    assert!(!finding.subject.contains(&token), "{}", finding.subject);
    assert_eq!(finding.value, 6);
    assert_eq!((finding.threshold, finding.target), (5, 0));
    assert_eq!(finding.detector.remedy, "allow_or_script");
    let lines = finding.evidence.lines().join("\n");
    assert!(!lines.contains(&token), "{lines}");
    assert!(lines.contains("local:demo#1: 3 denials"), "{lines}");
    assert!(lines.contains("local:demo#2: 3 denials"), "{lines}");
    assert!(
        !format!("{:?}", detection.findings).contains(&token),
        "no raw target reaches a finding"
    );
    assert!(
        !detection.findings.iter().any(|f| f.subject.contains("rm")),
        "{:#?}",
        detection.findings
    );

    // The six permission denials on one item only: nothing.
    let mut scene = items(5);
    deny(&mut scene, 1, DenialSource::Permission, &target, 6);
    let detection = run(&scene);
    assert!(
        of(&detection, DENIED_TARGET_ACROSS_ITEMS).is_empty(),
        "{:#?}",
        detection.findings
    );
}

/// A target and a verdict command whose token a zero-width space splits (#138): `redact` alone
/// sees no token shape, so the subject must be scrubbed (cleaned first) to lose the token.
#[test]
fn a_refused_target_with_a_zero_width_character_is_scrubbed() {
    let body = "a".repeat(36);
    let split = format!("ghp_\u{200B}{body}");
    let target = format!("deploy {split}");
    let mut scene = items(5);
    deny(&mut scene, 1, DenialSource::Permission, &target, 3);
    deny(&mut scene, 2, DenialSource::Permission, &target, 3);
    let command = format!("deploy {split} && cargo test");
    verdict(&mut scene, 1, &command, 700_000, RunResult::Pass);
    verdict(&mut scene, 2, &command, 700_000, RunResult::Pass);
    let detection = run(&scene);
    for detector in [DENIED_TARGET_ACROSS_ITEMS, SLOW_VERDICT] {
        let found = of(&detection, detector);
        assert_eq!(found.len(), 1, "{found:#?}");
        let subject = &found[0].subject;
        assert!(subject.contains("deploy [redacted]"), "{subject}");
        assert!(!subject.contains(&body), "{subject}");
        assert!(!subject.contains('\u{200B}'), "{subject}");
    }
    assert!(
        !format!("{:?}", detection.findings).contains(&body),
        "no split token reaches a finding"
    );
}

#[test]
fn a_verdict_slower_than_the_threshold_fires() {
    let mut scene = items(5);
    verdict(&mut scene, 1, "cargo test -q", 700_000, RunResult::Pass);
    verdict(&mut scene, 2, "cargo test -q", 300_000, RunResult::Timeout);
    verdict(&mut scene, 3, "cargo test -q", 1_000, RunResult::Pass);
    verdict(&mut scene, 4, "make check", 2_000, RunResult::Pass);
    verdict(&mut scene, 5, "make check", 3_000, RunResult::Fail);
    budget_stop(&mut scene, 1);
    budget_stop(&mut scene, 4);
    let detection = run(&scene);
    let found = of(&detection, SLOW_VERDICT);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(finding.subject_kind, "command");
    assert_eq!(finding.subject, "cargo test -q");
    assert_eq!(finding.value, 2);
    assert_eq!((finding.threshold, finding.target), (2, 0));
    assert_eq!(finding.detector.remedy, "faster_verdict");
    let lines = finding.evidence.lines().join("\n");
    assert!(lines.contains("700000 ms, pass"), "{lines}");
    assert!(lines.contains("timeout"), "{lines}");

    let found = of(&detection, BUDGET_STOPS);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(finding.detector.metric, "budget_stops");
    assert_eq!(
        (finding.subject_kind, finding.subject.as_str()),
        ("repo", ".")
    );
    assert_eq!(finding.value, 2);
    assert_eq!((finding.threshold, finding.target), (2, 0));

    // One slow run and one budget stop: nothing.
    let mut scene = items(5);
    verdict(&mut scene, 1, "cargo test -q", 700_000, RunResult::Pass);
    verdict(&mut scene, 2, "cargo test -q", 1_000, RunResult::Pass);
    budget_stop(&mut scene, 1);
    let detection = run(&scene);
    assert!(detection.findings.is_empty(), "{:#?}", detection.findings);
}

/// #402: budget stops and slow verdicts get distinct remedies in their proposal rows
/// (`mutant_next_budget_stop_uses_slow_verdict_remedy` gives the budget stop V1's advice).
#[test]
fn budget_stop_uses_budget_remedy() {
    let mut scene = items(5);
    budget_stop(&mut scene, 1);
    budget_stop(&mut scene, 4);
    verdict(&mut scene, 2, "cargo test -q", 700_000, RunResult::Pass);
    verdict(&mut scene, 3, "cargo test -q", 300_000, RunResult::Timeout);
    let detection = run(&scene);
    let proposals = crate::reconcile(&detection.findings, &[], scope().to_ms);
    let opened = |detector: Detector| {
        proposals
            .writes
            .iter()
            .find_map(|write| match write {
                Write::ProposalOpened(new) if new.detector == detector.id => Some(new),
                _ => None,
            })
            .unwrap()
    };

    let budget = opened(BUDGET_STOPS);
    assert_eq!(budget.remedy, "review_budget_stop");
    assert_eq!(budget.repo, REPO);
    assert_eq!(budget.provider, "claude");
    assert_eq!(budget.subject_kind, bosun_core::proposal::SubjectKind::Repo);
    assert_eq!(
        budget.evidence_json,
        r#"["2 items stopped by their budget","item local:demo#1","item local:demo#4"]"#
    );

    let slow = opened(SLOW_VERDICT);
    assert_eq!(slow.remedy, "faster_verdict");
    assert_eq!(slow.subject, "cargo test -q");
}

fn slow_closes(wall_ms: u64) -> Vec<ItemHistory> {
    let mut scene = items(6);
    for (history, elapsed_ms) in scene.iter_mut().zip([12, 14, 15, 17, 18, 20]) {
        history.timings.push(timing(
            1,
            wall_ms,
            &[("worktree close", false, elapsed_ms * 1000)],
        ));
    }
    scene
}

#[test]
fn a_step_slow_in_every_attempt_fires_with_its_median_and_its_slowest_attempts() {
    let scene = slow_closes(300_000);
    let detection = run(&scene);
    let found = of(&detection, SLOW_STEP);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(
        (finding.subject_kind, finding.subject.as_str()),
        ("step", "worktree close")
    );
    assert_eq!(finding.detector.remedy, "faster_loop_step");
    assert_eq!(finding.detector.metric, "step_ms_per_attempt");
    assert_eq!(finding.detector.unit, "ms_per_attempt");
    assert_eq!(
        (finding.value, finding.threshold, finding.target),
        (16_000, 10_000, 8_000)
    );
    assert_eq!((finding.sample, finding.sample_unit), (6, "attempt"));
    assert_eq!(
        (finding.impact_bytes, finding.impact_eqv_estimate),
        (0, None)
    );
    assert_eq!(
        finding.evidence,
        Evidence::Steps(StepEvidence {
            total_ms: 96_000,
            share_ppm: 53_333,
            attempts: [(6, 20_000), (5, 18_000), (4, 17_000)]
                .map(|(n, ms)| StepAttempt {
                    item: id(n),
                    attempt: 1,
                    ms
                })
                .to_vec(),
        })
    );
    assert_eq!(
        finding.evidence.lines(),
        [
            "96000 ms in the window (53333 ppm of wall time excluding parks)".to_owned(),
            format!("{} attempt 1: 20000 ms", id(6)),
            format!("{} attempt 1: 18000 ms", id(5)),
            format!("{} attempt 1: 17000 ms", id(4)),
        ]
    );
}

#[test]
fn a_slow_step_under_one_percent_of_the_wall_time_is_silent() {
    let detection = run(&slow_closes(3_600_000));
    assert!(of(&detection, SLOW_STEP).is_empty(), "{detection:#?}");
    assert!(
        !detection
            .insufficient
            .iter()
            .any(|i| i.detector == SLOW_STEP.id)
    );
}

#[test]
fn the_session_and_the_verdict_are_never_a_slow_step() {
    let mut scene = items(5);
    for history in &mut scene {
        history.timings.push(timing(
            1,
            300_000,
            &[
                ("session", false, 120_000),
                ("verdict", false, 60_000),
                ("base verdict", true, 59_000),
                ("parked", false, 30_000),
                ("store write", false, 11_000),
            ],
        ));
    }
    let detection = run(&scene);
    assert!(of(&detection, SLOW_STEP).is_empty(), "{detection:#?}");
    assert!(
        !detection
            .insufficient
            .iter()
            .any(|i| i.detector == SLOW_STEP.id)
    );
}

#[test]
fn only_the_largest_slow_step_of_a_group_is_reported() {
    let mut scene = items(6);
    for (i, history) in scene.iter_mut().enumerate() {
        let mut steps = vec![("claim", false, 15_000), ("setup", false, 16_000)];
        if i < 4 {
            steps.push(("setup", true, 25_000));
        }
        if i < 2 {
            steps.push(("worktree close", false, 50_000));
        }
        history.timings.push(timing(1, 300_000, &steps));
    }
    let detection = run(&scene);
    let found = of(&detection, SLOW_STEP);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].subject, "setup (nested)");
    assert_eq!((found[0].value, found[0].sample), (25_000, 4));

    let table = bosun_core::default_table();
    let inputs = inputs(&table, &[], &[], &scene, &[]);
    let measure = value_of(SLOW_STEP.id, &inputs, scope(), "claude", "setup (nested)").unwrap();
    assert_eq!((measure.value, measure.sample), (25_000, 4));
    assert!(measure.sufficient);
}

#[test]
fn fewer_than_five_timed_attempts_are_insufficient_for_a_slow_step() {
    let scene = slow_closes(300_000);
    let detection = run(&scene[..4]);
    assert!(of(&detection, SLOW_STEP).is_empty(), "{detection:#?}");
    assert!(
        detection
            .insufficient
            .iter()
            .any(|i| i.detector == SLOW_STEP.id)
    );
}

#[test]
fn only_outermost_parks_are_removed_from_the_wall_time() {
    let mut scene = items(1);
    for attempt in 1..=5 {
        attempt_at(&mut scene, 1, attempt, T + DAY);
        scene[0].timings.push(timing(
            attempt,
            3_600_000,
            &[
                ("parked", false, 2_600_000),
                ("parked", true, 20_000),
                ("claim", false, 10_000),
            ],
        ));
    }
    attempt_at(&mut scene, 1, 6, T - DAY);
    scene[0]
        .timings
        .push(timing(6, 3_600_000, &[("claim", false, 60_000)]));

    let detection = run(&scene);
    let found = of(&detection, SLOW_STEP);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!((found[0].value, found[0].sample), (10_000, 5));
    let Evidence::Steps(evidence) = &found[0].evidence else {
        panic!("{:#?}", found[0].evidence);
    };
    assert_eq!((evidence.total_ms, evidence.share_ppm), (50_000, 10_000));
}

/// An item flaky in its attempts 1 and 2 before the window, then resumed in it: only the attempt
/// that started in the window counts, for F1 and R1 alike
/// (`mutant_heat_loop_attempts_unwindowed` counts every attempt).
#[test]
fn a_flaky_test_of_an_attempt_before_the_window_is_not_counted() {
    const TEST: &str = "store::tests::shared_flag";
    let mut scene = items(5);
    for n in 1..=5 {
        let history = item(&mut scene, n);
        // Attempt 1 started before the window; the arrows are in it.
        history.runs[0].started_ms = T - 3 * DAY;
    }
    attempt_at(&mut scene, 1, 2, T - 2 * DAY);
    flaky(&mut scene, 1, 1, &[TEST]);
    flaky(&mut scene, 1, 2, &[TEST]);
    attempt_at(&mut scene, 1, 3, T + DAY);
    flaky(&mut scene, 1, 3, &[TEST]);
    for n in 1..=5 {
        deny(&mut scene, n, DenialSource::Permission, "rm -rf target", 2);
    }
    let detection = run(&scene);
    assert_eq!(
        of(&detection, FLAKY_TEST_ACROSS_ATTEMPTS),
        Vec::<&Finding>::new(),
        "{detection:#?}"
    );
    assert_eq!(
        of(&detection, DENIED_TARGET_ACROSS_ITEMS),
        Vec::<&Finding>::new(),
        "{detection:#?}"
    );

    // Its attempt 2 in the window: F1 counts two attempts.
    item(&mut scene, 1)
        .runs
        .iter_mut()
        .find(|r| r.attempt == 2)
        .unwrap()
        .started_ms = T + DAY;
    let detection = run(&scene);
    let found = of(&detection, FLAKY_TEST_ACROSS_ATTEMPTS);
    assert_eq!(found.len(), 1, "{detection:#?}");
    assert_eq!(found[0].value, 2, "{found:#?}");
    let lines = found[0].evidence.lines().join("\n");
    assert!(!lines.contains("attempt 1"), "{lines}");
}

#[test]
fn items_with_a_failed_attempt_fire_once_for_the_repository() {
    let token = format!("ghp_{}", "a".repeat(36));
    let refusal = format!(
        "the push carried {token}
second line"
    );
    let mut scene = items(5);
    attempt_ended(&mut scene, 1, 1, AttemptState::Fail, None);
    attempt_ended(&mut scene, 1, 2, AttemptState::Pass, None);
    attempt_ended(&mut scene, 3, 1, AttemptState::Fail, Some(&refusal));
    attempt_ended(&mut scene, 3, 2, AttemptState::Pass, None);
    let detection = run(&scene);
    let found = of(&detection, ITEMS_WITH_FAILED_ATTEMPTS);
    assert_eq!(found.len(), 1, "{found:#?}");
    let finding = found[0];
    assert_eq!(
        (finding.subject_kind, finding.subject.as_str()),
        ("repo", ".")
    );
    assert_eq!(finding.value, 2);
    assert_eq!((finding.threshold, finding.target), (2, 0));
    assert_eq!(finding.detector.remedy, "split_or_fix_verdict");
    assert_eq!(finding.detector.metric, "items_with_failed_attempts");
    let lines = finding.evidence.lines().join(
        "
",
    );
    assert!(lines.contains("2 items needed another attempt"), "{lines}");
    assert!(lines.contains("local:demo#1: attempt 1 fail"), "{lines}");
    assert!(lines.contains("local:demo#3: attempt 1 fail"), "{lines}");
    assert!(lines.contains("refused: the push carried"), "{lines}");
    assert!(!lines.contains("second line"), "{lines}");
    assert!(!lines.contains("attempt 2"), "{lines}");
    assert!(!lines.contains(&token), "{lines}");
    assert!(
        !format!("{:?}", detection.findings).contains(&token),
        "no raw refusal reaches a finding"
    );

    // The follow-up measures the same value.
    let table = bosun_core::default_table();
    let inputs = inputs(&table, &[], &[], &scene, &[]);
    let measure = value_of(
        ITEMS_WITH_FAILED_ATTEMPTS.id,
        &inputs,
        scope(),
        "claude",
        ".",
    )
    .expect("A1 is known to the follow-up");
    assert_eq!((measure.value, measure.sample), (2, 5));

    // Only item 1 failed: nothing.
    let mut scene = items(5);
    attempt_ended(&mut scene, 1, 1, AttemptState::Fail, None);
    attempt_ended(&mut scene, 1, 2, AttemptState::Pass, None);
    let detection = run(&scene);
    assert_eq!(
        of(&detection, ITEMS_WITH_FAILED_ATTEMPTS),
        Vec::<&Finding>::new(),
        "{detection:#?}"
    );
}

#[test]
fn a_passing_killed_or_limited_attempt_is_not_a_failed_one() {
    let mut scene = items(5);
    attempt_ended(&mut scene, 1, 1, AttemptState::Pass, None);
    attempt_ended(&mut scene, 2, 1, AttemptState::Killed, None);
    attempt_ended(&mut scene, 3, 1, AttemptState::Limited, None);
    attempt_ended(&mut scene, 4, 1, AttemptState::Flaky, None);
    attempt_ended(&mut scene, 5, 1, AttemptState::Pass, None);
    let detection = run(&scene);
    assert_eq!(
        of(&detection, ITEMS_WITH_FAILED_ATTEMPTS),
        Vec::<&Finding>::new(),
        "{detection:#?}"
    );

    // Item 5 timed out in the window; item 1 failed before the window and once in it.
    attempt_ended(&mut scene, 5, 2, AttemptState::Timeout, None);
    let history = item(&mut scene, 1);
    history.attempts[0].attempt.state = AttemptState::Fail;
    history.attempts[0].started_ms = T - 3 * DAY;
    attempt_ended(&mut scene, 1, 2, AttemptState::Fail, None);
    let detection = run(&scene);
    let found = of(&detection, ITEMS_WITH_FAILED_ATTEMPTS);
    assert_eq!(found.len(), 1, "{detection:#?}");
    assert_eq!(found[0].value, 2, "{found:#?}");
    let lines = found[0].evidence.lines().join(
        "
",
    );
    assert!(lines.contains("local:demo#1: attempt 2 fail"), "{lines}");
    assert!(lines.contains("local:demo#5: attempt 2 timeout"), "{lines}");
    assert!(!lines.contains("attempt 1"), "{lines}");
}
