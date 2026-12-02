//! Codex waits are session events. A resumed transcript can contain calls from several runs.

use std::collections::BTreeMap;

use bosun_api::{ReflectSession, ReflectToolGaps};
use bosun_store::{RunRow, SessionToolRow};

use super::{Command, finish_commands};
use crate::detect::tools::overlap;

pub(super) const PROVIDER: &str = "codex";
const NO_RECORDS: &str =
    "no Codex tool records for the measured runs (run `bosun reingest` for older rollouts)";
const NO_MEASURED_PAIRS: &str = "no Codex tool pairs with timestamps inside a measured run (run `bosun reingest` if earlier records were imported by an older parser)";

pub(super) type CallsBySession<'a> = BTreeMap<&'a str, Vec<&'a SessionToolRow>>;

pub(super) struct MeasuredAttempt<'a> {
    pub session_ms: u64,
    pub runs: Vec<&'a RunRow>,
}

struct RunWindow {
    attempt: usize,
    from: i64,
    to: i64,
}

impl RunWindow {
    fn clip(&self, from: i64, to: i64) -> Option<(i64, i64)> {
        let clipped = (from.max(self.from), to.min(self.to));
        (clipped.0 < clipped.1 || (from == to && (self.from..self.to).contains(&from)))
            .then_some(clipped)
    }
}

pub(super) fn session_figures(
    session_ms: u64,
    attempts: &[MeasuredAttempt<'_>],
    calls: &CallsBySession<'_>,
) -> (
    Result<ReflectSession, &'static str>,
    Option<ReflectToolGaps>,
) {
    if attempts.is_empty() {
        return (Err("no measured Codex session time"), None);
    }
    let mut windows = BTreeMap::<&str, Vec<RunWindow>>::new();
    for (index, attempt) in attempts.iter().enumerate() {
        for run in &attempt.runs {
            let windows = windows.entry(run.transcript_key()).or_default();
            if let Some(to) = run.ended_ms
                && run.started_ms < to
                && attempt.session_ms > 0
            {
                windows.push(RunWindow {
                    attempt: index,
                    from: run.started_ms,
                    to,
                });
            }
        }
    }

    let mut commands = BTreeMap::<String, Command<'_>>::new();
    let mut waits = vec![Vec::new(); attempts.len()];
    let mut gaps = ReflectToolGaps {
        missing_results: 0,
        unattributable: 0,
    };
    for (session, windows) in windows {
        for call in calls.get(session).into_iter().flatten() {
            let Some(name) = &call.name else {
                gaps.unattributable += 1;
                continue;
            };
            if !call.result_seen {
                gaps.missing_results += 1;
                continue;
            }
            let mut intervals = Vec::new();
            if let Some((from, to)) = call.call_ts_ms.zip(call.result_ts_ms) {
                for window in &windows {
                    if let Some((from, to)) = window.clip(from, to) {
                        let interval = (session, from, to);
                        waits[window.attempt].push(interval);
                        intervals.push(interval);
                    }
                }
            }
            if intervals.is_empty() {
                gaps.unattributable += 1;
                continue;
            }
            let subject = call
                .head
                .as_ref()
                .map_or_else(|| name.clone(), |head| format!("{name} {head}"));
            let command = commands.entry(subject).or_default();
            command.calls += 1;
            command.sessions.insert(session);
            command.durations.push(overlap(&intervals).0);
        }
    }

    let untimed_calls = gaps.missing_results + gaps.unattributable;
    let gaps = (untimed_calls > 0).then_some(gaps);
    if waits.iter().all(Vec::is_empty) {
        let reason = if gaps.is_some() {
            NO_MEASURED_PAIRS
        } else {
            NO_RECORDS
        };
        return (Err(reason), gaps);
    }
    let tools_ms = waits
        .iter()
        .zip(attempts)
        .map(|(intervals, attempt)| {
            // Mutant (`mutant_night_codex_counts_overlap_twice`): sum overlapping waits.
            let ms = if bosun_mutant::mutant!("mutant_night_codex_counts_overlap_twice") {
                intervals
                    .iter()
                    .map(|&(_, from, to)| to.abs_diff(from))
                    .fold(0, u64::saturating_add)
            } else {
                overlap(intervals).0
            };
            ms.min(attempt.session_ms)
        })
        .sum();
    let (commands, more_commands) = finish_commands(commands, session_ms);
    (
        Ok(ReflectSession {
            session_ms,
            tools_ms,
            model_ms: session_ms - tools_ms,
            subagent_ms: 0,
            untimed_calls,
            commands,
            more_commands,
        }),
        gaps,
    )
}
