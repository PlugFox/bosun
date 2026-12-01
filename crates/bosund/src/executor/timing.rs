//! The timing of an attempt's steps (#255): how long each step of the loop took and how many
//! git processes it started, kept in memory for the last [`KEPT`] attempts, and one log line
//! per attempt when it ends.
//!
//! A step is timed with a guard, [`Timings::span`], dropped when the step is over. A span
//! started while another span of the same attempt is open is nested in it (the base verdict in
//! the claim, say): it is listed, but the sums of an attempt ([`AttemptTime::top`], the log
//! line) count only the outermost spans, so nothing is counted twice and the rest of the
//! attempt's wall time is what no span covers.
//!
//! In worktree mode, `worktree open` is nested in `claim`. Each `setup` is nested in the
//! claim, a verdict or session preparation; `verdict checkout` and its `worktree close` are
//! nested in `base verdict` or `verdict`. `landing` and the item's final `worktree close`
//! are outermost. The loop records `parked` as an outermost step at the wake, with no git
//! count or span held across loop turns ([`Timings::record`]).
//!
//! The git processes are counted with [`bosun_git::watch_spawns`] on the directories the loop
//! names ([`Timings::count_git_in`]): the repository's checkout, and the worktree root in
//! worktree mode. A span counts every git process started there while it is open, its own and
//! those of a task running beside it (the outbox drainer's report, say).
//!
//! The steps before a claim that belong to no attempt (the lint of a Ready card, cached by its
//! body, and the check of the checkout and the identity before a claim) are kept under attempt
//! 0 of their item, which never ends.
//!
//! An ended attempt's wall time and its sums per step and nesting are stored in milliseconds.
//! An attempt still in flight when the daemon stops has no timing row, and attempt 0 is
//! kept only in memory.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bosun_core::ItemId;
use bosun_store::StepSum;

/// How many attempts (and attempt-0 records of the steps before a claim) are kept.
pub(crate) const KEPT: usize = 64;

/// A timed step of the loop. The letters are those of the steps of an attempt in #255.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Step {
    /// A1: the static lint of a Ready card (cached by its body), and again inside the claim.
    Lint,
    /// A2: the clean checkout and the identity checks before a claim.
    ReadyToClaim,
    /// B: the claim task, from the board write to the snapshot row.
    Claim,
    /// The target fetch, sweep and opening of the item's worktree.
    WorktreeOpen,
    /// A configured setup command.
    Setup,
    /// B4: the base of the claim.
    BaseCapture,
    /// B5: the verdict on the base commit, with the restore of the checkout after it.
    BaseVerdict,
    /// The making of a throwaway checkout for a verdict.
    VerdictCheckout,
    /// B7: git's own configuration at claim.
    GitConfigCapture,
    /// C1: the ignored files before the attempt's first session, and their row.
    Guards,
    /// C3: the identity bundle and the fail-closed checks before a session.
    Identity,
    /// C4-C11: the reset, the prompt, the session files, the environment, the trailers, the
    /// start head and the run row.
    SessionPrepare,
    /// C12: from the spawn to the exit of the agent.
    Session,
    /// C13: the kill of what the session left and the drain of its pipes.
    Drain,
    /// C14: the session's commit range and its end row.
    SessionEnd,
    /// The wait from parking to the wake.
    Parked,
    /// D: the guards of #59 and the verdict preconditions.
    Preconditions,
    /// E: a verdict run.
    Verdict,
    /// A landing task.
    Landing,
    /// A transition's write (one store commit with its outbox rows).
    StoreWrite,
    /// F: the set-aside of an item that did not end Done.
    SetAside,
    /// The closing of an item's worktree or a verdict checkout.
    WorktreeClose,
}

impl Step {
    /// Every step, in the order of an attempt.
    pub(crate) const ALL: [Self; 22] = [
        Self::Lint,
        Self::ReadyToClaim,
        Self::Claim,
        Self::WorktreeOpen,
        Self::Setup,
        Self::BaseCapture,
        Self::BaseVerdict,
        Self::VerdictCheckout,
        Self::GitConfigCapture,
        Self::Guards,
        Self::Identity,
        Self::SessionPrepare,
        Self::Session,
        Self::Drain,
        Self::SessionEnd,
        Self::Parked,
        Self::Preconditions,
        Self::Verdict,
        Self::Landing,
        Self::StoreWrite,
        Self::SetAside,
        Self::WorktreeClose,
    ];

    /// The step's name in the log line and the store.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Lint => "lint",
            Self::ReadyToClaim => "ready to claim",
            Self::Claim => "claim",
            Self::WorktreeOpen => "worktree open",
            Self::Setup => "setup",
            Self::BaseCapture => "base capture",
            Self::BaseVerdict => "base verdict",
            Self::VerdictCheckout => "verdict checkout",
            Self::GitConfigCapture => "git config capture",
            Self::Guards => "guards",
            Self::Identity => "identity",
            Self::SessionPrepare => "session prepare",
            Self::Session => "session",
            Self::Drain => "drain",
            Self::SessionEnd => "session end",
            Self::Parked => "parked",
            Self::Preconditions => "preconditions",
            Self::Verdict => "verdict",
            Self::Landing => "landing",
            Self::StoreWrite => "store write",
            Self::SetAside => "set aside",
            Self::WorktreeClose => "worktree close",
        }
    }
}

/// One timed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepTime {
    pub(crate) step: Step,
    /// The attempt it belongs to; 0 for a step before a claim.
    pub(crate) attempt: u32,
    pub(crate) elapsed: Duration,
    /// The git processes started meanwhile under the counted directories.
    pub(crate) git: usize,
    /// Started while another span of the same attempt was open.
    pub(crate) nested: bool,
}

/// The steps of one attempt and its wall time.
#[derive(Debug, Clone)]
pub(crate) struct AttemptTime {
    pub(crate) attempt: u32,
    /// From its first span's start to its end, or to now while it has not ended.
    pub(crate) total: Duration,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the scenes"))]
    pub(crate) ended: bool,
    pub(crate) steps: Vec<StepTime>,
}

impl AttemptTime {
    pub(super) fn total_ms(&self) -> u64 {
        millis(self.total)
    }

    /// The sum of the spans of each step, with nested spans grouped separately.
    pub(super) fn step_sums(&self) -> Vec<StepSum> {
        let mut sums = BTreeMap::<_, (u32, Duration, u64)>::new();
        for span in &self.steps {
            // Mutant (`mutant_timing_record_merges_nested`): nested spans count as outermost.
            let nested =
                span.nested && !bosun_mutant::mutant!("mutant_timing_record_merges_nested");
            let (spans, elapsed, git) = sums.entry((span.step, nested)).or_default();
            *spans += 1;
            *elapsed += span.elapsed;
            *git += span.git as u64;
        }
        sums.into_iter()
            .map(|((step, nested), (spans, elapsed, git))| StepSum {
                step: step.name().to_owned(),
                nested,
                spans,
                elapsed_ms: millis(elapsed),
                git,
            })
            .collect()
    }

    /// Its outermost spans: those the sums count.
    pub(crate) fn top(&self) -> impl Iterator<Item = &StepTime> {
        self.steps.iter().filter(|s| !s.nested)
    }

    /// What no outermost span covers.
    pub(crate) fn unaccounted(&self) -> Duration {
        let covered: Duration = self.top().map(|s| s.elapsed).sum();
        self.total.saturating_sub(covered)
    }
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug)]
struct Record {
    item: ItemId,
    attempt: u32,
    started: Instant,
    ended: Option<Instant>,
    /// The spans open now.
    open: usize,
    steps: Vec<StepTime>,
    /// The log line written when the attempt ended.
    line: Option<String>,
}

impl Record {
    fn time(&self) -> AttemptTime {
        let end = self.ended.unwrap_or_else(Instant::now);
        AttemptTime {
            attempt: self.attempt,
            total: end.saturating_duration_since(self.started),
            ended: self.ended.is_some(),
            steps: self.steps.clone(),
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    records: VecDeque<Record>,
    dirs: Vec<PathBuf>,
}

impl Inner {
    fn index_of(&self, item: &ItemId, attempt: u32) -> Option<usize> {
        self.records
            .iter()
            .rposition(|r| r.attempt == attempt && r.item == *item)
    }

    fn find(&mut self, item: &ItemId, attempt: u32) -> Option<&mut Record> {
        let index = self.index_of(item, attempt)?;
        self.records.get_mut(index)
    }

    fn find_or_start(&mut self, item: &ItemId, attempt: u32, started: Instant) -> &mut Record {
        if let Some(index) = self.index_of(item, attempt) {
            return &mut self.records[index];
        }
        if self.records.len() >= KEPT {
            self.records.pop_front();
        }
        self.records.push_back_mut(Record {
            item: item.clone(),
            attempt,
            started,
            ended: None,
            open: 0,
            steps: Vec::new(),
            line: None,
        })
    }
}

/// The timings of a loop's attempts (one loop: one repository).
#[derive(Debug, Default)]
pub(crate) struct Timings {
    inner: Mutex<Inner>,
}

impl Timings {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The directories whose git processes the spans started from now on count.
    pub(crate) fn count_git_in(&self, dirs: Vec<PathBuf>) {
        self.lock().dirs = dirs;
    }

    /// Times `step` of `item`'s `attempt` until the guard is dropped.
    pub(crate) fn span(&self, item: &ItemId, attempt: u32, step: Step) -> Span<'_> {
        let mut inner = self.lock();
        let watches = inner.dirs.iter().map(bosun_git::watch_spawns).collect();
        let started = Instant::now();
        let record = inner.find_or_start(item, attempt, started);
        let nested = record.open > 0;
        record.open += 1;
        Span {
            timings: self,
            item: item.clone(),
            attempt,
            step,
            started,
            watches,
            nested,
        }
    }

    /// Records a completed outermost step with a known duration and no git count.
    pub(crate) fn record(&self, item: &ItemId, attempt: u32, step: Step, elapsed: Duration) {
        let now = Instant::now();
        let started = now.checked_sub(elapsed).unwrap_or(now);
        let mut inner = self.lock();
        let record = inner.find_or_start(item, attempt, started);
        record.steps.push(StepTime {
            step,
            attempt,
            elapsed,
            git: 0,
            nested: false,
        });
    }

    /// Stops the wall time of `item`'s `attempt` and returns its log line and record (the first
    /// time only; `None` for an attempt with no timing record, or attempt 0).
    pub(crate) fn end(&self, item: &ItemId, attempt: u32) -> Option<(String, AttemptTime)> {
        if attempt == 0 {
            return None;
        }
        let mut inner = self.lock();
        let record = inner.find(item, attempt)?;
        if record.ended.is_some() {
            return None;
        }
        record.ended = Some(Instant::now());
        let time = record.time();
        let line = line(item, &time);
        record.line = Some(line.clone());
        Some((line, time))
    }

    /// Ends every unfinished attempt of `item` and returns their lines and records.
    pub(crate) fn end_item(&self, item: &ItemId) -> Vec<(String, AttemptTime)> {
        let open: Vec<u32> = self
            .lock()
            .records
            .iter()
            .filter(|r| r.item == *item && r.attempt > 0 && r.ended.is_none())
            .map(|r| r.attempt)
            .collect();
        open.into_iter()
            .filter_map(|attempt| self.end(item, attempt))
            .collect()
    }

    /// Every step of `item` kept, attempt 0 included, in the order they ended.
    #[cfg(test)]
    pub(crate) fn of(&self, item: &ItemId) -> Vec<StepTime> {
        self.lock()
            .records
            .iter()
            .filter(|r| r.item == *item)
            .flat_map(|r| r.steps.iter().cloned())
            .collect()
    }

    /// The attempts of `item` kept (attempt 0 not among them), in their order.
    #[cfg(test)]
    pub(crate) fn attempts(&self, item: &ItemId) -> Vec<AttemptTime> {
        let mut attempts: Vec<AttemptTime> = self
            .lock()
            .records
            .iter()
            .filter(|r| r.item == *item && r.attempt > 0)
            .map(Record::time)
            .collect();
        attempts.sort_by_key(|a| a.attempt);
        attempts
    }

    /// The log line of `item`'s `attempt`, once it ended.
    #[cfg(test)]
    pub(crate) fn line(&self, item: &ItemId, attempt: u32) -> Option<String> {
        self.lock().find(item, attempt)?.line.clone()
    }
}

/// The log line of an ended attempt: its wall time, the sum of each step's outermost spans in
/// the order of an attempt, what no span covers and the git processes counted.
fn line(item: &ItemId, time: &AttemptTime) -> String {
    let secs = |d: Duration| format!("{:.1} s", d.as_secs_f64());
    let mut text = format!(
        "{item}: attempt {} took {}:",
        time.attempt,
        secs(time.total)
    );
    let mut first = true;
    for step in Step::ALL {
        let spans: Vec<&StepTime> = time.top().filter(|s| s.step == step).collect();
        if spans.is_empty() {
            continue;
        }
        let sum: Duration = spans.iter().map(|s| s.elapsed).sum();
        let sep = if first { " " } else { ", " };
        first = false;
        let _ = write!(text, "{sep}{} {}", step.name(), secs(sum));
    }
    let git: usize = time.top().map(|s| s.git).sum();
    let _ = write!(text, "; other {}; {git} git", secs(time.unaccounted()));
    text
}

/// A step being timed; recorded when dropped.
#[derive(Debug)]
pub(crate) struct Span<'a> {
    timings: &'a Timings,
    item: ItemId,
    attempt: u32,
    step: Step,
    started: Instant,
    watches: Vec<bosun_git::SpawnWatch>,
    nested: bool,
}

impl Span<'_> {
    /// The span as started at `at` (before the guard was made: a spawn timed from before it).
    #[must_use]
    pub(crate) fn since(mut self, at: Instant) -> Self {
        self.started = self.started.min(at);
        self
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        let git = self.watches.iter().map(bosun_git::SpawnWatch::count).sum();
        let mut inner = self.timings.lock();
        let Some(record) = inner.find(&self.item, self.attempt) else {
            // Its record was dropped for a newer attempt's.
            return;
        };
        record.open = record.open.saturating_sub(1);
        record.started = record.started.min(self.started);
        record.steps.push(StepTime {
            step: self.step,
            attempt: self.attempt,
            elapsed,
            git,
            nested: self.nested,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A span inside another of the same attempt is nested and left out of the sums; the line
    /// names the attempt and each outermost step once; an attempt ends once.
    #[test]
    fn a_nested_span_is_listed_but_not_summed() {
        let timings = Timings::default();
        let item = ItemId::new("demo#1");
        {
            let _claim = timings.span(&item, 1, Step::Claim);
            let _base = timings.span(&item, 1, Step::BaseVerdict);
        }
        drop(timings.span(&item, 1, Step::Verdict));
        drop(timings.span(&item, 0, Step::Lint));
        let steps = timings.of(&item);
        let nested: Vec<(Step, bool)> = steps.iter().map(|s| (s.step, s.nested)).collect();
        assert_eq!(
            nested,
            [
                (Step::BaseVerdict, true),
                (Step::Claim, false),
                (Step::Verdict, false),
                (Step::Lint, false)
            ]
        );
        let (line, _) = timings.end(&item, 1).unwrap();
        assert!(line.starts_with("demo#1: attempt 1 took "), "{line}");
        assert!(line.contains(": claim "), "{line}");
        assert!(line.contains(", verdict "), "{line}");
        assert!(!line.contains("base verdict"), "{line}");
        assert!(timings.end(&item, 1).is_none(), "an attempt ends once");
        assert_eq!(timings.line(&item, 1), Some(line));
        let attempts = timings.attempts(&item);
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].top().count(), 2);
    }

    #[test]
    fn a_recorded_step_is_outermost_and_counts_no_git() {
        let timings = Timings::default();
        let item = ItemId::new("demo#1");
        let elapsed = Duration::from_secs(3);
        {
            let _claim = timings.span(&item, 1, Step::Claim);
            timings.record(&item, 1, Step::Parked, elapsed);
        }
        let (line, attempt) = timings.end(&item, 1).unwrap();
        let parked = attempt.top().find(|s| s.step == Step::Parked).unwrap();
        assert_eq!(
            (parked.attempt, parked.elapsed, parked.git),
            (1, elapsed, 0)
        );
        assert!(line.contains(", parked 3.0 s"), "{line}");
    }

    #[test]
    fn the_record_of_an_ended_attempt_sums_each_step_by_nesting() {
        let timings = Timings::default();
        let item = ItemId::new("demo#1");
        {
            let _claim = timings.span(&item, 1, Step::Claim);
            let _base = timings.span(&item, 1, Step::BaseVerdict);
        }
        drop(timings.span(&item, 1, Step::Verdict));
        drop(timings.span(&item, 1, Step::Verdict));

        let (_, record) = timings.end(&item, 1).unwrap();
        assert!(record.ended);
        let sums = record.step_sums();
        let groups: Vec<_> = sums
            .iter()
            .map(|step| (step.step.as_str(), step.nested, step.spans))
            .collect();
        assert_eq!(
            groups,
            [
                ("claim", false, 1),
                ("base verdict", true, 1),
                ("verdict", false, 2)
            ]
        );
        let verdict_elapsed: Duration = record
            .steps
            .iter()
            .filter(|span| span.step == Step::Verdict)
            .map(|span| span.elapsed)
            .sum();
        assert_eq!(u128::from(sums[2].elapsed_ms), verdict_elapsed.as_millis());
    }

    /// The records are bounded: the oldest attempt goes first.
    #[test]
    fn only_the_last_attempts_are_kept() {
        let timings = Timings::default();
        for n in 0..=KEPT {
            let item = ItemId::new(format!("demo#{n}"));
            drop(timings.span(&item, 1, Step::Session));
        }
        assert_eq!(timings.of(&ItemId::new("demo#0")), []);
        assert_eq!(timings.of(&ItemId::new(format!("demo#{KEPT}"))).len(), 1);
    }
}
