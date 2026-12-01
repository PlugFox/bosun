//! The loop detectors, over the items' histories rather than the transcripts: F1 and F2 (#44 D,
//! flaky tests that share state), R1 (#210, a target the permission lists refuse across items),
//! V1 (#210, slow or timed-out verdict runs), S1 (#340, slow loop steps), B1 (#210, items
//! stopped by their budget) and A1 (#11 D, items that needed another attempt).
//!
//! - An item belongs to the provider of its last session, as [`closed_items`] decides; an item
//!   without a session is skipped. An item counts when it has an arrow in the window; of it, a
//!   flaky test, a denial and a timing count when their attempt started in the window (its
//!   attempt row's start, or else its first session's), so the attempts
//!   of an item resumed after a fix landed do not count again in the follow-up's window; a
//!   verdict run when it started in the window; a budget stop when its arrow to `needs_you` is
//!   in the window; a failed attempt (stored state `fail` or `timeout`) when it started in the
//!   window. `pass` and `flaky` passed, `killed` and `limited` were parks that resume the same
//!   attempt, the other states are in flight: none of them is a failed attempt.
//! - S1 measures the median step time over attempts with the step. The group's timed attempts
//!   supply the minimum sample and the wall time, less time parked at the outermost level.
//! - A loop finding has no bytes (`impact_bytes` 0, no estimate), so it ranks after every byte
//!   detector.
//! - What a subject names is scrubbed here ([`bosun_core::publish::scrub`]: invisible
//!   characters out, then redacted, #138; then cut to [`SUBJECT_CAP`] bytes): no raw refused
//!   target, refusal or verdict command reaches a finding, not even a token split by a zero-width
//!   character.
//!
//! [`closed_items`]: crate::metrics::closed_items

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use bosun_core::proposal::SubjectKind;
use bosun_core::publish::{redact, scrub};
use bosun_core::{AttemptState, RunResult};
use bosun_store::{AttemptTimingRow, DenialSource, ItemHistory};

use super::{
    AttemptsEvidence, BUDGET_STOPS, BudgetEvidence, Context, DENIED_TARGET_ACROSS_ITEMS,
    DenialEvidence, Detector, Evidence, FLAKY_TEST_ACROSS_ATTEMPTS, FLAKY_TESTS_IN_ONE_MODULE,
    FailedItem, Finding, ITEMS_WITH_FAILED_ATTEMPTS, MAX_SESSIONS, SLOW_STEP, SLOW_VERDICT,
    SlowRun, StepAttempt, StepEvidence, TestAttempt, TestEvidence, VerdictEvidence,
};
use crate::exact::Scope;

/// The bytes a refused target or a verdict command keeps in a subject, after redaction.
pub(crate) const SUBJECT_CAP: usize = 200;

/// The grouping F2's evidence names: a module prefix, an approximation of a crate.
const MODULE_PREFIX: &str = "module_prefix";

/// One verdict run of a command.
#[derive(Debug, Clone, Copy)]
struct Verdict<'a> {
    item: &'a str,
    attempt: u32,
    run: u32,
    duration_ms: Option<u64>,
    result: Option<RunResult>,
}

/// One step's elapsed time in an attempt.
#[derive(Debug, Clone, Copy)]
struct Step<'a> {
    item: &'a str,
    attempt: u32,
    ms: u64,
}

/// What the loop detectors count of one group's items.
#[derive(Debug, Default)]
pub(crate) struct LoopRows<'a> {
    /// Per test name, the (item, attempt) pairs it was flaky in.
    flaky: BTreeMap<&'a str, BTreeSet<(&'a str, u32)>>,
    /// Per (item, attempt), its flaky tests.
    attempts: BTreeMap<(&'a str, u32), BTreeSet<&'a str>>,
    /// Per subject `<tool> <redacted target>`, the permission denials per item.
    denials: BTreeMap<String, BTreeMap<&'a str, u64>>,
    /// Per redacted verdict command, its runs in the window.
    verdicts: BTreeMap<String, Vec<Verdict<'a>>>,
    /// Per step subject (including nesting), its timings in the window.
    steps: BTreeMap<String, Vec<Step<'a>>>,
    timed_attempts: u64,
    /// Timed attempts' wall time, less their outermost parked steps.
    active_ms: u128,
    /// The items with an arrow to `needs_you` for their budget in the window.
    budget: BTreeSet<&'a str>,
    /// Per item, its failed attempts of the window.
    failed: BTreeMap<&'a str, Failed>,
}

/// The failed attempts of one item.
#[derive(Debug, Default)]
struct Failed {
    /// The number and the state name of each, by number.
    attempts: BTreeSet<(u32, &'static str)>,
    /// The first line of the first refusal of the first of them that has one, scrubbed.
    refusal: Option<String>,
}

/// Whether an attempt in `state` failed: its verdict failed or timed out.
fn failed(state: AttemptState) -> bool {
    // Mutant (`mutant_heat_a1_counts_every_attempt`): every attempt is a failed one.
    bosun_mutant::mutant!("mutant_heat_a1_counts_every_attempt")
        || matches!(state, AttemptState::Fail | AttemptState::Timeout)
}

/// `text` scrubbed (cleaned of invisible characters, then redacted, #138), then cut to
/// [`SUBJECT_CAP`] bytes at a char boundary.
fn redacted(text: &str) -> String {
    // Mutant (`mutant_heat_loop_subject_redact_only`): the subject is only redacted, so a token
    // split by a zero-width character keeps all but that character.
    let mut out = if bosun_mutant::mutant!("mutant_heat_loop_subject_redact_only") {
        redact(text)
    } else {
        scrub(text)
    };
    if out.len() > SUBJECT_CAP {
        let mut end = SUBJECT_CAP;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

/// The subject of a denial of `tool` on `target`: the tool and its redacted target, or the tool
/// alone when there is no target.
fn denial_subject(tool: &str, target: Option<&str>) -> String {
    let target = target.unwrap_or_default();
    // Mutant (`mutant_heat_denial_target_unredacted`): denials are grouped and named by the raw
    // target.
    let target = if bosun_mutant::mutant!("mutant_heat_denial_target_unredacted") {
        target.to_owned()
    } else {
        redacted(target)
    };
    let target = target.trim();
    if target.is_empty() {
        tool.to_owned()
    } else {
        format!("{tool} {target}")
    }
}

/// The stored name of a verdict run's result.
fn result_name(result: RunResult) -> &'static str {
    match result {
        RunResult::Pass => "pass",
        RunResult::Fail => "fail",
        RunResult::Timeout => "timeout",
        RunResult::Unready => "unready",
    }
}

/// When the attempt `attempt` of `history` started: its attempt row's start, or else its first
/// session's; `None` when the history holds neither.
fn attempt_start(history: &ItemHistory, attempt: u32) -> Option<i64> {
    history
        .attempts
        .iter()
        .find(|a| a.attempt.number == attempt)
        .map(|a| a.started_ms)
        .or_else(|| {
            history
                .runs
                .iter()
                .filter(|r| r.attempt == attempt)
                .map(|r| r.started_ms)
                .min()
        })
}

/// The module prefixes of a test name, longest first: `a::b::t` has `a::b::` and `a::`.
fn prefixes(test: &str) -> impl Iterator<Item = &str> {
    test.rmatch_indices("::")
        .map(move |(at, _)| &test[..at + 2])
}

impl<'a> LoopRows<'a> {
    /// What the loop detectors count of `history` in `scope`; the item's repository and
    /// provider, or `None` for an item out of the scope or without a session.
    pub(crate) fn add(
        &mut self,
        history: &'a ItemHistory,
        scope: Scope<'_>,
    ) -> Option<(&'a str, &'a str)> {
        let repo = history.item.repo.as_str();
        if !scope.holds_repo(Some(repo)) {
            return None;
        }
        let provider = history.runs.last()?.provider.as_str();
        let in_range = |ts: i64| ts >= scope.from_ms && ts < scope.to_ms;
        if !history.transitions.iter().any(|t| in_range(t.ts_ms)) {
            return None;
        }
        let item = history.item.item.id.0.as_str();
        // Mutant (`mutant_heat_loop_attempts_unwindowed`): every attempt counts.
        let counted = |attempt: u32| {
            bosun_mutant::mutant!("mutant_heat_loop_attempts_unwindowed")
                || attempt_start(history, attempt).is_some_and(in_range)
        };
        for (attempt, test) in history.flaky_tests.iter().filter(|(a, _)| counted(*a)) {
            self.flaky
                .entry(test.as_str())
                .or_default()
                .insert((item, *attempt));
            self.attempts
                .entry((item, *attempt))
                .or_default()
                .insert(test.as_str());
        }
        for denial in &history.denials {
            if denial.source != DenialSource::Permission || !counted(denial.attempt) {
                continue;
            }
            let subject = denial_subject(&denial.tool, denial.target.as_deref());
            *self
                .denials
                .entry(subject)
                .or_default()
                .entry(item)
                .or_default() += 1;
        }
        for verdict in history.verdicts.iter().filter(|v| in_range(v.started_ms)) {
            self.verdicts
                .entry(redacted(&verdict.command))
                .or_default()
                .push(Verdict {
                    item,
                    attempt: verdict.attempt,
                    run: verdict.run,
                    duration_ms: verdict.duration_ms,
                    result: verdict.result,
                });
        }
        for timing in history.timings.iter().filter(|t| counted(t.attempt)) {
            self.add_timing(item, timing);
        }
        let budget = history.transitions.iter().any(|t| {
            t.to == "needs_you" && t.to_detail.as_deref() == Some("budget") && in_range(t.ts_ms)
        });
        if budget {
            self.budget.insert(item);
        }
        let mut attempts: Vec<_> = history
            .attempts
            .iter()
            .filter(|a| failed(a.attempt.state) && counted(a.attempt.number))
            .collect();
        attempts.sort_by_key(|a| a.attempt.number);
        if !attempts.is_empty() {
            let refusal = attempts
                .iter()
                .find_map(|a| a.refusal.first())
                .map(|r| redacted(r.lines().next().unwrap_or_default()));
            let entry = self.failed.entry(item).or_default();
            entry.attempts.extend(
                attempts
                    .iter()
                    .map(|a| (a.attempt.number, a.attempt.state.as_str())),
            );
            if entry.refusal.is_none() {
                entry.refusal = refusal;
            }
        }
        Some((repo, provider))
    }

    fn add_timing(&mut self, item: &'a str, timing: &AttemptTimingRow) {
        self.timed_attempts += 1;
        let mut active_ms = timing.total_ms;
        for step in &timing.steps {
            match step.step.as_str() {
                "parked" => {
                    if !step.nested {
                        active_ms = active_ms.saturating_sub(step.elapsed_ms);
                    }
                    continue;
                }
                "verdict" | "base verdict" | "store write" => continue,
                // Mutant (`mutant_heat_s1_counts_session`): the session is a subject.
                "session" if !bosun_mutant::mutant!("mutant_heat_s1_counts_session") => continue,
                _ => {}
            }
            let subject = if step.nested {
                format!("{} (nested)", step.step)
            } else {
                step.step.clone()
            };
            self.steps.entry(subject).or_default().push(Step {
                item,
                attempt: timing.attempt,
                ms: step.elapsed_ms,
            });
        }
        self.active_ms += u128::from(active_ms);
    }

    /// Whether nothing was counted.
    pub(crate) fn is_empty(&self) -> bool {
        self.flaky.is_empty()
            && self.denials.is_empty()
            && self.verdicts.is_empty()
            && self.timed_attempts == 0
            && self.budget.is_empty()
            && self.failed.is_empty()
    }

    /// `other`'s rows added to these.
    pub(crate) fn merge(&mut self, other: Self) {
        for (test, pairs) in other.flaky {
            self.flaky.entry(test).or_default().extend(pairs);
        }
        for (pair, tests) in other.attempts {
            self.attempts.entry(pair).or_default().extend(tests);
        }
        for (subject, items) in other.denials {
            let mine = self.denials.entry(subject).or_default();
            for (item, n) in items {
                *mine.entry(item).or_default() += n;
            }
        }
        for (command, runs) in other.verdicts {
            self.verdicts.entry(command).or_default().extend(runs);
        }
        for (subject, attempts) in other.steps {
            self.steps.entry(subject).or_default().extend(attempts);
        }
        self.timed_attempts += other.timed_attempts;
        self.active_ms += other.active_ms;
        self.budget.extend(other.budget);
        for (item, failed) in other.failed {
            let mine = self.failed.entry(item).or_default();
            mine.attempts.extend(failed.attempts);
            if mine.refusal.is_none() {
                mine.refusal = failed.refusal;
            }
        }
    }

    /// The flaky tests of the attempt `pair` under `prefix`.
    fn under(&self, pair: &(&'a str, u32), prefix: &str) -> BTreeSet<&'a str> {
        self.attempts
            .get(pair)
            .into_iter()
            .flatten()
            .copied()
            .filter(|test| test.starts_with(prefix))
            .collect()
    }
}

/// Whether `detector` is one of this module's.
pub(crate) fn is_loop(detector: Detector) -> bool {
    [
        FLAKY_TEST_ACROSS_ATTEMPTS,
        FLAKY_TESTS_IN_ONE_MODULE,
        DENIED_TARGET_ACROSS_ITEMS,
        SLOW_VERDICT,
        SLOW_STEP,
        BUDGET_STOPS,
        ITEMS_WITH_FAILED_ATTEMPTS,
    ]
    .contains(&detector)
}

/// S1's sample counts attempts with the step. Other loop detectors count closed items.
pub(crate) fn sample(
    detector: Detector,
    context: &Context<'_, '_>,
    subject: &str,
) -> (u64, &'static str) {
    if detector == SLOW_STEP {
        (
            context
                .loops
                .steps
                .get(subject)
                .map_or(0, |a| a.len() as u64),
            "attempt",
        )
    } else {
        (context.closed_items, "closed_item")
    }
}

/// Whether the group has enough timed attempts for S1.
pub(crate) fn s1_sufficient(context: &Context<'_, '_>) -> bool {
    context.loops.timed_attempts >= context.thresholds.s1_min_attempts
}

/// Whether a verdict run is slow: longer than the threshold, or timed out.
fn slow(run: &Verdict<'_>, context: &Context<'_, '_>) -> bool {
    run.result == Some(RunResult::Timeout)
        || run
            .duration_ms
            .is_some_and(|ms| ms > context.thresholds.v1_slow_ms)
}

fn slowest_first<'a>(attempts: &[Step<'a>]) -> Vec<Step<'a>> {
    let mut sorted = attempts.to_vec();
    sorted.sort_unstable_by_key(|a| (Reverse(a.ms), a.item, a.attempt));
    sorted
}

/// The median of the sorted step times, rounded down to a whole millisecond.
fn step_median(sorted: &[Step<'_>]) -> u64 {
    let n = sorted.len();
    u64::midpoint(sorted[(n - 1) / 2].ms, sorted[n / 2].ms)
}

/// The value of `detector` for `subject` in `context`'s group (0 for a subject it never saw):
/// F1 the attempts the test was flaky in, F2 the most flaky tests under the prefix in one
/// attempt, R1 the permission denials of the subject, V1 the slow runs of the command, S1 the
/// median time of the step, B1 the items stopped by their budget, A1 the items with a failed
/// attempt.
pub(crate) fn value(detector: Detector, context: &Context<'_, '_>, subject: &str) -> u64 {
    let rows = context.loops;
    match detector.id {
        id if id == FLAKY_TEST_ACROSS_ATTEMPTS.id => {
            rows.flaky.get(subject).map_or(0, |p| p.len() as u64)
        }
        id if id == FLAKY_TESTS_IN_ONE_MODULE.id => rows
            .attempts
            .keys()
            .map(|pair| rows.under(pair, subject).len() as u64)
            .max()
            .unwrap_or(0),
        id if id == DENIED_TARGET_ACROSS_ITEMS.id => {
            rows.denials.get(subject).map_or(0, |i| i.values().sum())
        }
        id if id == SLOW_VERDICT.id => rows.verdicts.get(subject).map_or(0, |runs| {
            runs.iter().filter(|r| slow(r, context)).count() as u64
        }),
        id if id == SLOW_STEP.id => rows
            .steps
            .get(subject)
            .map_or(0, |attempts| step_median(&slowest_first(attempts))),
        id if id == BUDGET_STOPS.id => rows.budget.len() as u64,
        id if id == ITEMS_WITH_FAILED_ATTEMPTS.id => rows.failed.len() as u64,
        _ => 0,
    }
}

/// The findings of `detector` in one group.
pub(crate) fn run(detector: Detector, context: &Context<'_, '_>) -> Vec<Finding> {
    match detector.id {
        id if id == FLAKY_TEST_ACROSS_ATTEMPTS.id => f1(context),
        id if id == FLAKY_TESTS_IN_ONE_MODULE.id => f2(context),
        id if id == DENIED_TARGET_ACROSS_ITEMS.id => r1(context),
        id if id == SLOW_VERDICT.id => v1(context),
        id if id == SLOW_STEP.id => s1(context),
        id if id == BUDGET_STOPS.id => b1(context),
        id if id == ITEMS_WITH_FAILED_ATTEMPTS.id => a1(context),
        _ => Vec::new(),
    }
}

/// A finding of `detector` about `subject`: exact, without bytes.
fn finding(
    context: &Context<'_, '_>,
    detector: Detector,
    (subject_kind, subject): (&'static str, String),
    (value, threshold, target): (u64, u64, u64),
    evidence: Evidence,
) -> Finding {
    let (sample, sample_unit) = sample(detector, context, &subject);
    Finding {
        detector,
        repo: context.repo.to_owned(),
        provider: context.provider.to_owned(),
        subject_kind,
        subject,
        value,
        threshold,
        target,
        sample,
        sample_unit,
        window_from_ms: context.scope.from_ms,
        window_to_ms: context.scope.to_ms,
        impact_bytes: 0,
        impact_eqv_estimate: None,
        evidence,
    }
}

/// The evidence of the attempts `attempts`, each with its tests.
fn tests_evidence<'s>(
    grouping: Option<&'static str>,
    attempts: impl Iterator<Item = (&'s str, u32, Vec<&'s str>)>,
) -> Evidence {
    let mut out = TestEvidence {
        grouping,
        attempts: Vec::new(),
        attempts_total: 0,
    };
    for (item, attempt, tests) in attempts {
        out.attempts_total += 1;
        if out.attempts.len() < MAX_SESSIONS {
            out.attempts.push(TestAttempt {
                item: item.to_owned(),
                attempt,
                tests: tests.into_iter().map(str::to_owned).collect(),
            });
        }
    }
    Evidence::Tests(out)
}

/// F1: per test, the distinct (item, attempt) pairs it was flaky in.
fn f1(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_f1_threshold_inf`): F1 never fires.
    let threshold = if bosun_mutant::mutant!("mutant_heat_f1_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.f1_attempts
    };
    let mut out = Vec::new();
    for (test, pairs) in &context.loops.flaky {
        let value = value(FLAKY_TEST_ACROSS_ATTEMPTS, context, test);
        if value >= threshold {
            let evidence =
                tests_evidence(None, pairs.iter().map(|(item, n)| (*item, *n, vec![*test])));
            out.push(finding(
                context,
                FLAKY_TEST_ACROSS_ATTEMPTS,
                ("test", (*test).to_owned()),
                (value, threshold, 0),
                evidence,
            ));
        }
    }
    out
}

/// F2: per attempt, each flaky test's longest module prefix that at least the threshold of the
/// attempt's flaky tests share; one finding per prefix, however many attempts show it.
fn f2(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_f2_threshold_inf`): F2 never fires.
    let threshold = if bosun_mutant::mutant!("mutant_heat_f2_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.f2_tests
    };
    let rows = context.loops;
    // Per prefix, the attempts that show it.
    let mut found: BTreeMap<&str, BTreeSet<(&str, u32)>> = BTreeMap::new();
    for (pair, tests) in &rows.attempts {
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        for test in tests {
            for prefix in prefixes(test) {
                *counts.entry(prefix).or_default() += 1;
            }
        }
        for test in tests {
            if let Some(prefix) = prefixes(test).find(|p| counts[p] >= threshold) {
                found.entry(prefix).or_default().insert(*pair);
            }
        }
    }
    let mut out = Vec::new();
    for (prefix, pairs) in found {
        let value = value(FLAKY_TESTS_IN_ONE_MODULE, context, prefix);
        let evidence = tests_evidence(
            Some(MODULE_PREFIX),
            pairs.iter().map(|pair| {
                let tests = rows.under(pair, prefix).into_iter().collect();
                (pair.0, pair.1, tests)
            }),
        );
        out.push(finding(
            context,
            FLAKY_TESTS_IN_ONE_MODULE,
            ("test", prefix.to_owned()),
            (value, threshold, 1),
            evidence,
        ));
    }
    out
}

/// R1: per tool and redacted target, the permission denials, on enough items.
fn r1(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_r1_threshold_inf`): R1 never fires.
    let threshold = if bosun_mutant::mutant!("mutant_heat_r1_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.r1_denials
    };
    let mut out = Vec::new();
    for (subject, items) in &context.loops.denials {
        let value = value(DENIED_TARGET_ACROSS_ITEMS, context, subject);
        if value < threshold || (items.len() as u64) < context.thresholds.r1_items {
            continue;
        }
        let evidence = DenialEvidence {
            denials: value,
            items: items
                .iter()
                .take(MAX_SESSIONS)
                .map(|(item, n)| (redact(item), *n))
                .collect(),
            items_total: items.len() as u64,
        };
        out.push(finding(
            context,
            DENIED_TARGET_ACROSS_ITEMS,
            ("tool_target", subject.clone()),
            (value, threshold, 0),
            Evidence::Denials(evidence),
        ));
    }
    out
}

/// V1: per redacted verdict command, its runs slower than the threshold or timed out.
fn v1(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_v1_threshold_inf`): V1 (and B1) never fire.
    let threshold = if bosun_mutant::mutant!("mutant_heat_v1_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.v1_runs
    };
    let mut out = Vec::new();
    for (command, runs) in &context.loops.verdicts {
        let value = value(SLOW_VERDICT, context, command);
        if value < threshold {
            continue;
        }
        let slow: Vec<&Verdict<'_>> = runs.iter().filter(|r| slow(r, context)).collect();
        let evidence = VerdictEvidence {
            runs: slow
                .iter()
                .take(MAX_SESSIONS)
                .map(|r| SlowRun {
                    item: r.item.to_owned(),
                    attempt: r.attempt,
                    run: r.run,
                    duration_ms: r.duration_ms,
                    result: r.result.map(result_name),
                })
                .collect(),
            runs_total: slow.len() as u64,
        };
        out.push(finding(
            context,
            SLOW_VERDICT,
            ("command", command.clone()),
            (value, threshold, 0),
            Evidence::Verdicts(evidence),
        ));
    }
    out
}

/// S1: the qualifying step that took the most time in the window, ties by subject name.
fn s1(context: &Context<'_, '_>) -> Vec<Finding> {
    let rows = context.loops;
    let threshold = context.thresholds.s1_ms;
    let mut candidates = Vec::new();
    for (subject, attempts) in &rows.steps {
        let total_ms: u128 = attempts.iter().map(|a| u128::from(a.ms)).sum();
        let share_ppm = (total_ms * 1_000_000)
            .checked_div(rows.active_ms)
            .unwrap_or(0);
        // Mutant (`mutant_heat_s1_ignores_share`): the step's share does not gate the finding.
        if share_ppm < u128::from(context.thresholds.s1_share_ppm)
            && !bosun_mutant::mutant!("mutant_heat_s1_ignores_share")
        {
            continue;
        }
        let sorted = slowest_first(attempts);
        let value = step_median(&sorted);
        if value >= threshold {
            candidates.push((total_ms, subject, value, share_ppm, sorted));
        }
    }
    candidates.sort_unstable_by_key(|(total, subject, ..)| (Reverse(*total), *subject));
    // Mutant (`mutant_heat_s1_reports_every_step`): every qualifying step is a finding.
    if !bosun_mutant::mutant!("mutant_heat_s1_reports_every_step") {
        candidates.truncate(1);
    }
    candidates
        .into_iter()
        .map(|(total_ms, subject, value, share_ppm, sorted)| {
            let evidence = StepEvidence {
                total_ms,
                share_ppm,
                attempts: sorted
                    .into_iter()
                    .take(3)
                    .map(|a| StepAttempt {
                        item: a.item.to_owned(),
                        attempt: a.attempt,
                        ms: a.ms,
                    })
                    .collect(),
            };
            finding(
                context,
                SLOW_STEP,
                (SubjectKind::Step.as_str(), subject.clone()),
                (value, threshold, value / 2),
                Evidence::Steps(evidence),
            )
        })
        .collect()
}

/// B1: the items of the group stopped by their budget.
fn b1(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_v1_threshold_inf`): B1 (and V1) never fire.
    let threshold = if bosun_mutant::mutant!("mutant_heat_v1_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.b1_items
    };
    let value = value(BUDGET_STOPS, context, ".");
    if value < threshold {
        return Vec::new();
    }
    let items = &context.loops.budget;
    let evidence = BudgetEvidence {
        items: items
            .iter()
            .take(MAX_SESSIONS)
            .map(|i| (*i).to_owned())
            .collect(),
        items_total: items.len() as u64,
    };
    vec![finding(
        context,
        BUDGET_STOPS,
        ("repo", ".".to_owned()),
        (value, threshold, 0),
        Evidence::Budget(evidence),
    )]
}

/// A1: the items of the group that needed another attempt (one failed in the window).
fn a1(context: &Context<'_, '_>) -> Vec<Finding> {
    // Mutant (`mutant_heat_a1_threshold_inf`): A1 never fires.
    let threshold = if bosun_mutant::mutant!("mutant_heat_a1_threshold_inf") {
        u64::MAX
    } else {
        context.thresholds.a1_items
    };
    let value = value(ITEMS_WITH_FAILED_ATTEMPTS, context, ".");
    if value < threshold {
        return Vec::new();
    }
    let failed = &context.loops.failed;
    let evidence = AttemptsEvidence {
        items: failed
            .iter()
            .take(MAX_SESSIONS)
            .map(|(item, failed)| FailedItem {
                item: (*item).to_owned(),
                attempts: failed.attempts.iter().copied().collect(),
                refusal: failed.refusal.clone(),
            })
            .collect(),
        items_total: failed.len() as u64,
    };
    vec![finding(
        context,
        ITEMS_WITH_FAILED_ATTEMPTS,
        ("repo", ".".to_owned()),
        (value, threshold, 0),
        Evidence::Attempts(evidence),
    )]
}

#[cfg(test)]
mod tests;
