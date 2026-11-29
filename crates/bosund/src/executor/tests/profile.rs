//! The profile of an attempt (#255): every step of an attempt is timed, the breakdown of N
//! attempts is printed, and the git processes of one attempt are counted.

use super::*;
use crate::executor::timing::{AttemptTime, Step, StepTime};

/// The steps every attempt has.
const EVERY_ATTEMPT: [Step; 5] = [
    Step::Guards,
    Step::Session,
    Step::SessionEnd,
    Step::Preconditions,
    Step::Verdict,
];

/// The steps the first attempt of a claim has besides [`EVERY_ATTEMPT`].
const FIRST_ATTEMPT: [Step; 2] = [Step::Claim, Step::BaseVerdict];

/// Waits until `card`'s attempt `attempt` has ended in the loop's timings: its log line.
async fn attempt_line(scene: &Scene, card: u64, attempt: u32) -> String {
    let id = ItemId::new(format!("demo#{card}"));
    let mut line = None;
    wait_for(
        &format!("the log line of demo#{card}'s attempt {attempt}"),
        Duration::from_secs(30),
        async || {
            line = scene.timings.line(&id, attempt);
            line.is_some()
        },
    )
    .await;
    line.unwrap()
}

fn count(steps: &[StepTime], step: Step) -> usize {
    steps.iter().filter(|s| s.step == step).count()
}

/// One item, one passing attempt: its record holds each of the claim, the base verdict, the
/// guards, the session, its end, the preconditions and the verdict exactly once, and its log
/// line names the attempt (`mutant_timing_drops_verdict_step` never records the verdict).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_step_of_an_attempt_is_timed() {
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    let line = attempt_line(&scene, 1, 1).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
    assert!(line.starts_with("demo#1: attempt 1 took "), "{line}");

    let id = ItemId::new("demo#1");
    let attempts = scene.timings.attempts(&id);
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let steps = &attempts[0].steps;
    for step in FIRST_ATTEMPT.iter().chain(&EVERY_ATTEMPT) {
        assert_eq!(count(steps, *step), 1, "{step:?} in {steps:#?}");
    }
    // The line sums the outermost spans: the base verdict is inside the claim.
    for step in steps.iter().filter(|s| !s.nested) {
        assert!(line.contains(step.step.name()), "{:?} in {line}", step.step);
    }
    assert!(
        steps
            .iter()
            .any(|s| s.step == Step::BaseVerdict && s.nested),
        "{steps:#?}"
    );
    assert!(
        scene.timings.of(&id).len() > steps.len(),
        "the steps before the claim are kept under attempt 0"
    );
}

/// The table of `attempts`: per step, the sum, the mean per attempt and the git processes of
/// its outermost spans (nested ones in parentheses), then each attempt's total and what no span
/// covers. `before` are the steps before a claim (attempt 0).
fn table(attempts: &[(String, AttemptTime)], before: &[StepTime]) -> String {
    let n = u32::try_from(attempts.len()).unwrap().max(1);
    let secs = |d: Duration| format!("{:.3}", d.as_secs_f64());
    let mut text = format!(
        "{:<20} {:>5} {:>9} {:>9} {:>5}\n",
        "step", "spans", "sum s", "mean s", "git"
    );
    let all: Vec<&StepTime> = attempts.iter().flat_map(|(_, a)| &a.steps).collect();
    for step in Step::ALL {
        for nested in [false, true] {
            let spans: Vec<&&StepTime> = all
                .iter()
                .filter(|s| s.step == step && s.nested == nested)
                .collect();
            if spans.is_empty() {
                continue;
            }
            let sum: Duration = spans.iter().map(|s| s.elapsed).sum();
            let git: usize = spans.iter().map(|s| s.git).sum();
            let name = if nested {
                format!("  ({})", step.name())
            } else {
                step.name().to_owned()
            };
            let _ = writeln!(
                text,
                "{name:<20} {:>5} {:>9} {:>9} {git:>5}",
                spans.len(),
                secs(sum),
                secs(sum / n)
            );
        }
    }
    for step in Step::ALL {
        let spans: Vec<&StepTime> = before.iter().filter(|s| s.step == step).collect();
        if spans.is_empty() {
            continue;
        }
        let sum: Duration = spans.iter().map(|s| s.elapsed).sum();
        let git: usize = spans.iter().map(|s| s.git).sum();
        let _ = writeln!(
            text,
            "{:<20} {:>5} {:>9} {:>9} {git:>5}",
            format!("[{}]", step.name()),
            spans.len(),
            secs(sum),
            secs(sum / n)
        );
    }
    let total: Duration = attempts.iter().map(|(_, a)| a.total).sum();
    let other: Duration = attempts.iter().map(|(_, a)| a.unaccounted()).sum();
    let git: usize = attempts
        .iter()
        .flat_map(|(_, a)| a.top())
        .map(|s| s.git)
        .sum();
    let _ = writeln!(
        text,
        "{:<20} {:>5} {:>9} {:>9} {git:>5}",
        "total",
        attempts.len(),
        secs(total),
        secs(total / n)
    );
    let _ = writeln!(
        text,
        "{:<20} {:>5} {:>9} {:>9}",
        "unaccounted",
        "",
        secs(other),
        secs(other / n)
    );
    for (item, a) in attempts {
        let _ = writeln!(
            text,
            "  {item} attempt {}: {} s, unaccounted {} s",
            a.attempt,
            secs(a.total),
            secs(a.unaccounted())
        );
    }
    text
}

/// Four items that pass in one attempt and one whose verdict fails in both of its attempts:
/// N = 6. Prints the breakdown of every step over the six attempts, and every attempt has every
/// step of an attempt (the first of a claim the claim's too).
///
/// `cargo test -p bosund --bin bosund -- n_attempts_print_the_sum_of_each_step --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n_attempts_print_the_sum_of_each_step() {
    let scene = Scene::new().await;
    let mut cards: Vec<Card> = (1..=4)
        .map(|n| {
            card(
                n,
                "Passes",
                &format!("test -f f{n}.txt"),
                &format!("Item {n}."),
            )
        })
        .collect();
    cards.push(card(5, "Fails", "echo no; false", "Item five."));
    scene.write_board(&cards);
    for n in 1..=4 {
        scene.script(n, &[format!("commit f{n}.txt {n}")]);
    }
    scene.script(5, &["git commit --allow-empty -q -m five".to_owned()]);
    let (task, watcher) = scene.start(None);
    for n in 1..=5 {
        ended(&scene, n, Duration::from_secs(120)).await;
    }
    attempt_line(&scene, 5, 2).await;
    task.abort();
    watcher.abort();
    assert_eq!(
        scene.state(5).await,
        Some(State::NeedsYou(Reason::AttemptsExhausted))
    );

    let mut attempts = Vec::new();
    let mut before = Vec::new();
    for n in 1..=5 {
        let id = ItemId::new(format!("demo#{n}"));
        for a in scene.timings.attempts(&id) {
            attempts.push((id.to_string(), a));
        }
        before.extend(scene.timings.of(&id).into_iter().filter(|s| s.attempt == 0));
    }
    println!(
        "#255: the steps of {} attempts\n{}",
        attempts.len(),
        table(&attempts, &before)
    );
    assert_eq!(attempts.len(), 6);
    for (item, a) in &attempts {
        assert!(a.ended, "{item} attempt {}", a.attempt);
        let mut needed = EVERY_ATTEMPT.to_vec();
        if a.attempt == 1 {
            needed.extend(FIRST_ATTEMPT);
        }
        for step in needed {
            assert!(
                count(&a.steps, step) >= 1,
                "{item} attempt {} has no {step:?}: {:#?}",
                a.attempt,
                a.steps
            );
        }
    }
}

/// The git processes of one item with one passing attempt, its claim included, counted under
/// the scene's repository: at most [`ONE_ATTEMPT_GIT`]
/// (`mutant_git_preconditions_duplicate_spawns` reads HEAD and the log twice again).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_attempt_spawns_at_most_the_counted_git_processes() {
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let watch = bosun_git::watch_spawns(&scene.repo);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    attempt_line(&scene, 1, 1).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
    let commands = watch.commands();
    let split: Vec<(Step, usize)> = scene.timings.attempts(&ItemId::new("demo#1"))[0]
        .top()
        .filter(|s| s.git > 0)
        .map(|s| (s.step, s.git))
        .collect();
    // The total varies between runs and platforms by more than the mutant's two processes
    // (it stayed green on Linux at 8fe6520); the preconditions' own count does not, so it is
    // checked first.
    let preconditions: usize = split
        .iter()
        .filter(|(step, _)| *step == Step::Preconditions)
        .map(|(_, git)| git)
        .sum();
    assert!(
        preconditions <= PRECONDITIONS_GIT,
        "{preconditions} git processes in the preconditions, more than {PRECONDITIONS_GIT}; \
         by step: {split:?}"
    );
    assert!(
        commands.len() <= ONE_ATTEMPT_GIT,
        "{} git processes, more than {ONE_ATTEMPT_GIT}: {commands:?}; by step: {split:?}",
        commands.len()
    );
}

/// The git processes of the `preconditions` step itself, its guards' span apart, measured on
/// Windows on 2026-11-30 (the same in three runs): the mutant's second HEAD and log make 15.
const PRECONDITIONS_GIT: usize = 13;

/// The git processes of one claim and one passing attempt, measured on Windows after #255
/// removed the second `rev-parse HEAD` and `log` of the preconditions (44 before):
///
/// - before the claim, 5: the clean checkout (`status`) and the identity check (`config` twice,
///   `remote`, `var`);
/// - the claim, 9: the base (`rev-parse`, `symbolic-ref`, `for-each-ref`, `stash`), the
///   identity bundle of the base verdict (`config` twice), the restore check (`status`), git's
///   configuration (`rev-parse`, `config`);
/// - the session, 9: the ignored files (`status`), the identity (4), `rev-parse
///   --show-toplevel` and the start head, the end's head and range (`rev-parse`, `rev-list`);
/// - the preconditions, 11: the guards (`log`, `status`, `rev-parse`, `config`), then HEAD and
///   the log once, `status`, `merge-base`, `symbolic-ref`, `for-each-ref`, `stash`;
/// - the verdict, 2: the identity bundle (`config` twice);
/// - the outbox's reports, 6: a `rev-list` and a `diff` for each of three renderings.
const ONE_ATTEMPT_GIT: usize = 42;
