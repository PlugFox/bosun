//! The profile of an attempt (#255): every step of an attempt is timed, the breakdown of N
//! attempts is printed, and the git processes of one attempt are counted.
//!
//! # Parallelism
//!
//! #270 measured why the scenes slow down when several run at once. The machine has 24 logical
//! CPUs, Windows 11 build 26200, Git 2.50.0.windows.1. The four scenes were
//! `n_attempts_print_the_sum_of_each_step` (P), `seven_items_end_done_or_needs_you_and_board_edits_take_effect`
//! (S), `a_failing_resume_starts_a_fresh_session_from_the_last_commit` (R) and
//! `a_limit_parks_and_resumes_without_counting` (L), run with `cargo nextest run -p bosund
//! --success-output final -E '<the four>' --test-threads N`. Do not use `--no-capture`: nextest
//! then runs the tests one at a time whatever N is (the first runs did that; their summary was
//! the sum of the four). The measuring session's own daemon and agent were the only other load.
//! The scenes' wall times are in seconds, and "session" is the mean of `Step::Session` per
//! attempt over P's six attempts:
//!
//! | hooks                     | N | P    | S    | R    | L    | session |
//! |---------------------------|---|------|------|------|------|---------|
//! | before (full lookup)      | 1 | 43.6 | 80.8 | 11.5 |  8.8 | 4.31    |
//! | before                    | 2 | 58.3 | 93.0 | 14.7 | 10.5 | 5.90    |
//! | before                    | 4 | 55.7 | 74.0 | 23.2 | 17.9 | 5.48    |
//! | reduced to `exit 0`       | 1 | 23.1 | 39.7 |  6.2 |  6.3 | 0.71    |
//! | reduced to `exit 0`       | 4 | 27.7 | 36.3 |  9.2 |  9.2 | 0.85    |
//! | reduced to `exit 0`, again| 4 | 27.3 | 35.4 | 10.4 |  9.8 | 0.92    |
//! | after (the fast path)     | 1 | 17.6 | 26.4 |  5.4 |  4.9 | 0.66    |
//! | after                     | 2 | 29.2 | 38.1 |  8.3 |  7.6 | 1.29    |
//! | after                     | 4 | 34.3 | 41.8 | 18.9 | 17.5 | 1.31    |
//! | after, again              | 4 | 48.4 | 62.5 | 20.7 | 17.9 | 2.06    |
//!
//! Before the change, the per-step table at N = 4 summed to 32.9 s of `session` over 52.4 s of
//! the six attempts. Every other step stayed within its N = 1 range: the claim 0.6-1.1 s per
//! attempt, the preconditions 0.7-0.9 s and the verdict 0.5 s, with the same 227 daemon git. After
//! the change, at N = 1, the session is 4.0 s of 15.9 s.
//!
//! The cause was the trailer hooks' lookup of the repository's own hook (`bosun-git`'s
//! `trailer.rs`, "The fast path"). Each of the 9 hooks of one agent commit started about 8
//! processes through MSYS `sh` (forks for `$(...)`, two git, awk, dirname) to find no own hook.
//! With the hooks reduced to `exit 0`, the session fell from 4.3-5.9 s to 0.7-0.9 s per attempt,
//! and the whole scenes took half as long. The fast path gets the session to 0.66 s alone.
//! Under 4 at once it is 1.3-2.1 s, against 0.9 s with no hook work at all. What is left is
//! `prepare-commit-msg`'s own `rev-parse --show-toplevel` and three `interpret-trailers` per
//! commit, plus the spread between runs.
//!
//! Ruled out, with figures:
//! - The daemon's own git: 227 processes for the six attempts at every N and every hook
//!   variant. Its steps did not grow with N.
//! - A process start that serializes in the OS (a hidden console per child, the `.cmd` wrapper,
//!   Defender's scan on start): 20 `git rev-parse HEAD` took 2.84 s alone and 3.50 s for 4×20 at
//!   once, and 20 `sh -c true` took 0.78 s alone and 1.36 s for 4×20. Native starts run in
//!   parallel; the forks inside one MSYS `sh` were the expensive part.
//! - A global lock in the daemon or the harness (the store's writer, the spawn watch): the
//!   steps that take them (`store write`, 34 spans, 0.03 s in total) did not grow with N.
//!
//! The group size of `.config/nextest.toml` is unchanged: these four scenes are not the suite,
//! and no other size was measured.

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
pub(super) async fn attempt_line(scene: &Scene, card: u64, attempt: u32) -> String {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_time_parked_is_a_step_of_its_own() {
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "Limited", "test -f one.txt", "Item one.")]);
    scene.script(
        1,
        &[
            format!(
                "once {} replay {}",
                scene.path("limited").display(),
                Scene::stream("limit-no-reset.jsonl")
            ),
            format!("once {} exit 1", scene.path("limited-exit").display()),
            "commit one.txt one".to_owned(),
        ],
    );
    let deadline = SceneDeadline::new(Duration::from_secs(120));
    let (task, watcher) = scene.start(None);
    wait_by("the limit to park the item", &deadline, async || {
        let state = scene.state(1).await;
        assert!(!terminal(state), "the item ended before parking: {state:?}");
        matches!(
            state,
            Some(State::Parked(bosun_core::Park {
                reason: ParkReason::Limit,
                ..
            }))
        )
    })
    .await;
    let advanced = Duration::from_mins(16);
    scene.clock.advance(advanced);
    let state = ended_by(&scene, 1, &deadline).await;
    let line = attempt_line(&scene, 1, 1).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    let attempts = scene.timings.attempts(&ItemId::new("demo#1"));
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let attempt = &attempts[0];
    assert_eq!(count(&attempt.steps, Step::Parked), 1, "{attempt:#?}");
    let parked = attempt.top().find(|s| s.step == Step::Parked).unwrap();
    assert!(parked.elapsed >= advanced, "{parked:?}");
    let sessions: Vec<_> = attempt.top().filter(|s| s.step == Step::Session).collect();
    assert_eq!(sessions.len(), 2, "{attempt:#?}");
    let session_time: Duration = sessions.iter().map(|s| s.elapsed).sum();
    assert!(session_time < advanced, "{sessions:?}");
    assert!(line.contains(", parked "), "{line}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_attempts_step_timings_are_in_the_store() {
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    assert_eq!(state, State::Done(Outcome::Pass));

    let id = ItemId::new("demo#1");
    let mut timings = Vec::new();
    wait_for(
        "the stored timing of demo#1's attempt",
        Duration::from_secs(30),
        async || {
            timings = scene.store.reader().attempt_timings(&id).await.unwrap();
            !timings.is_empty()
        },
    )
    .await;
    task.abort();
    watcher.abort();

    assert_eq!(timings.len(), 1, "{timings:?}");
    let timing = &timings[0];
    assert_eq!(timing.attempt, 1);
    for (name, nested) in [
        ("claim", false),
        ("session", false),
        ("verdict", false),
        ("base verdict", true),
    ] {
        assert!(
            timing
                .steps
                .iter()
                .any(|step| step.step == name && step.nested == nested),
            "{name} with nested={nested} missing from {timing:?}"
        );
    }
    let covered: u64 = timing
        .steps
        .iter()
        .filter(|step| !step.nested)
        .map(|step| step.elapsed_ms)
        .sum();
    assert!(timing.total_ms >= covered, "{timing:?}");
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
/// (`mutant_git_preconditions_duplicate_spawns` reads HEAD and the log twice again). The count
/// includes the outbox's renderings (four in the measurement of [`ONE_ATTEMPT_GIT`]; fewer when
/// pending reports coalesce or render before the head moved), which run in the drainer's own
/// task: the test waits for the outbox to drain before it counts, else a count taken before the
/// drainer sent them is short of them and a duplicated spawn can stay under the bound. One
/// rendering's own git is checked exactly ([`RENDERING_GIT`]):
/// `mutant_outbox_report_duplicate_spawns` runs the diff stat twice in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_attempt_spawns_at_most_the_counted_git_processes() {
    let scene = Scene::new().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let watch = bosun_git::watch_spawns(&scene.repo);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    attempt_line(&scene, 1, 1).await;
    drained(&scene).await;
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
    // checked first. The outbox's renderings vary in number for the same reason (pending
    // reports coalesce, and a rendering before the head moved runs no git), so one rendering is
    // counted on its own. Nothing else runs git in the repository now (the loop is aborted and
    // the outbox drained), so its count is exact.
    let rendering = bosun_git::watch_spawns(&scene.repo);
    super::outbox::report_facts(
        scene.store.reader(),
        &ItemId::new("demo#1"),
        "One".to_owned(),
        "demo",
        Some(scene.repo.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        rendering.commands(),
        RENDERING_GIT,
        "the git commands of one rendering of demo#1's report"
    );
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
/// Windows on 2026-11-30, plus filter discovery for the ignored-file and clean-tree checks
/// (#345). The mutant's second HEAD and log make 17.
const PRECONDITIONS_GIT: usize = 15;

/// The git commands of one item-report rendering once the session moved the head
/// (`report_facts`: the range, then the diff stat); with `mutant_outbox_report_duplicate_spawns`,
/// three.
const RENDERING_GIT: &[&str] = &["rev-list", "diff"];

/// The git processes of one claim and one passing attempt, measured on Windows after #255
/// removed the second `rev-parse HEAD` and `log` of the preconditions (44 before), and again
/// after #272 made the count wait for the outbox to drain (the 42 of #255 had counted three of
/// the four renderings):
///
/// - before the claim, 6: the clean checkout (filter discovery, `status`) and the identity
///   check (`config` twice, `remote`, `var`);
/// - the claim, 10: the base (`rev-parse`, `symbolic-ref`, `for-each-ref`, `stash`), the
///   identity bundle of the base verdict (`config` twice), the restore check (filter
///   discovery, `status`), git's configuration (`rev-parse`, `config`);
/// - the session, 10: the ignored files (filter discovery, `status`), the identity (4),
///   `rev-parse --show-toplevel` and the start head, the end's head and range (`rev-parse`,
///   `rev-list`);
/// - the preconditions, 13: the guards (`log`, filter discovery, `status`, `rev-parse`, `config`),
///   then HEAD and the log once, filter discovery, `status`, `merge-base`, `symbolic-ref`,
///   `for-each-ref`, `stash`;
/// - the verdict, 2: the identity bundle (`config` twice);
/// - the outbox's reports, 8: a `rev-list` and a `diff --shortstat` for each of the four
///   renderings sent once the session had moved the head (one during the preconditions, one
///   during the verdict, two after it). A rendering before that runs no git.
const ONE_ATTEMPT_GIT: usize = 49;
