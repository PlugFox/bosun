//! `reflect.get` rolls up attempt timings and the stored cost of their run sessions.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use bosun_api::{
    Reflect, ReflectAttempt, ReflectCategory, ReflectGroup, ReflectStep, ReflectTokens, RepoRef,
};
use bosun_core::{Cost, PriceTable};
use bosun_store::{AttemptTimingRow, ItemHistory, Reader, StepSum, UsageRow};

use crate::detect::p90;
use crate::exact::{rates, split};
use crate::metrics::ppm;
use crate::{Inputs, Scope};

type Session<'a> = (&'a str, &'a str);

struct Attempt<'a> {
    history: &'a ItemHistory,
    number: u32,
    provider: &'a str,
}

impl<'a> Attempt<'a> {
    fn item(&self) -> &'a str {
        self.history.item.item.id.0.as_str()
    }

    fn sessions(&self) -> impl Iterator<Item = Session<'a>> + '_ {
        self.history
            .runs
            .iter()
            .filter(|run| run.attempt == self.number && run.provider == self.provider)
            .map(|run| (run.provider.as_str(), run.transcript_key()))
    }

    fn timing(&self) -> Option<&'a AttemptTimingRow> {
        self.history
            .timings
            .iter()
            .find(|timing| timing.attempt == self.number)
    }
}

/// Each attempt starting in scope. Until it has a run, it has no provider to group by.
fn attempts<'a>(
    histories: &'a [ItemHistory],
    scope: Scope<'_>,
) -> impl Iterator<Item = Attempt<'a>> {
    histories
        .iter()
        .filter(move |history| scope.holds_repo(Some(&history.item.repo)))
        .flat_map(move |history| {
            history.attempts.iter().filter_map(move |row| {
                if !(scope.from_ms..scope.to_ms).contains(&row.started_ms) {
                    return None;
                }
                let number = row.attempt.number;
                let first = history.runs.iter().find(|run| run.attempt == number)?;
                Some(Attempt {
                    history,
                    number,
                    provider: &first.provider,
                })
            })
        })
}

#[derive(Default)]
struct Step<'a> {
    samples: Vec<u64>,
    spans: u64,
    total_ms: u64,
    git: u64,
    max: Option<(Reverse<u64>, &'a str, u32)>,
}

impl<'a> Step<'a> {
    fn add(&mut self, step: &StepSum, item: &'a str, attempt: u32) {
        self.samples.push(step.elapsed_ms);
        self.spans += u64::from(step.spans);
        self.total_ms += step.elapsed_ms;
        self.git += step.git;
        let sample = (Reverse(step.elapsed_ms), item, attempt);
        self.max = Some(self.max.map_or(sample, |old| old.min(sample)));
    }

    fn finish(mut self, step: &str, nested: bool, wall_ms: u64) -> ReflectStep {
        self.samples.sort_unstable();
        let (Reverse(max_ms), item, attempt) = self.max.expect("step has a sample");
        ReflectStep {
            step: step.to_owned(),
            nested,
            attempts: self.samples.len() as u64,
            spans: self.spans,
            total_ms: self.total_ms,
            share_ppm: counts_toward_wall(nested).then(|| ppm(self.total_ms, wall_ms)),
            median_ms: lower_median(&self.samples),
            p90_ms: p90(&self.samples),
            max_ms,
            item: item.to_owned(),
            attempt,
            git: self.git,
        }
    }
}

fn counts_toward_wall(nested: bool) -> bool {
    // Mutant (`mutant_reflect_nested_in_share`): count nested time in the covered wall and
    // give nested steps their own shares.
    !nested || bosun_mutant::mutant!("mutant_reflect_nested_in_share")
}

fn lower_median(sorted: &[u64]) -> u64 {
    sorted
        .get(sorted.len().saturating_sub(1) / 2)
        .copied()
        .unwrap_or(0)
}

const CATEGORIES: [&str; 4] = ["input", "cache_read", "cache_write", "output"];

#[derive(Default)]
struct TokenFold([(u64, Cost); CATEGORIES.len()]);

impl TokenFold {
    fn add(&mut self, table: &PriceTable, row: &UsageRow) {
        let [input, short_write, long_write, read, output] =
            split(&row.tokens, &rates(table, row).unwrap_or_default());
        self.merge(&Self([
            input,
            read,
            (short_write.0 + long_write.0, short_write.1 + long_write.1),
            output,
        ]));
    }

    fn merge(&mut self, other: &Self) {
        for ((tokens, cost), (more_tokens, more_cost)) in self.0.iter_mut().zip(other.0) {
            *tokens += more_tokens;
            *cost = *cost + more_cost;
        }
    }

    fn cost(&self) -> Cost {
        self.0.iter().map(|(_, cost)| *cost).sum()
    }

    fn categories(self, unit: u128, total: u64) -> Vec<ReflectCategory> {
        let mut rows: Vec<_> = CATEGORIES
            .into_iter()
            .zip(self.0)
            .map(|(name, (tokens, cost))| (name, tokens, cost.picodollars))
            .collect();
        // Allocate the remaining whole tokens by largest fractional remainder, so the
        // displayed categories add up to the group's whole-token eqv.
        rows.sort_unstable_by_key(|&(name, _, cost)| (Reverse(cost % unit), name));
        let remaining = rows.iter().map(|row| row.2 % unit).sum::<u128>() / unit;
        let mut categories: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, (name, tokens, cost))| {
                let eqv = whole(cost / unit + u128::from((index as u128) < remaining));
                ReflectCategory {
                    category: name.to_owned(),
                    tokens,
                    eqv,
                    share_ppm: ppm(eqv, total),
                }
            })
            .collect();
        categories.sort_unstable_by(|left, right| {
            right
                .eqv
                .cmp(&left.eqv)
                .then_with(|| left.category.cmp(&right.category))
        });
        categories
    }
}

fn whole(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[derive(Default)]
struct Group<'a> {
    items: BTreeSet<&'a str>,
    attempts: u64,
    wall_ms: u64,
    parked_ms: u64,
    other_ms: u64,
    steps: BTreeMap<(&'a str, bool), Step<'a>>,
    slowest: Vec<ReflectAttempt>,
    seen: BTreeSet<Session<'a>>,
    tokens: TokenFold,
    attempt_eqv: Vec<u64>,
    commits: u64,
}

impl<'a> Group<'a> {
    fn add_tokens(
        &mut self,
        attempt: &Attempt<'a>,
        sessions: &BTreeMap<Session<'_>, TokenFold>,
        unit: u128,
    ) -> Option<u64> {
        let mut found = false;
        let mut tokens = TokenFold::default();
        for key in attempt.sessions() {
            if let Some(session) = sessions.get(&key) {
                found = true;
                // A resumed transcript is charged where it was first used, once in the group.
                if self.seen.insert(key) {
                    tokens.merge(session);
                }
            }
        }
        if found {
            let eqv = whole(tokens.cost().picodollars / unit);
            self.tokens.merge(&tokens);
            self.attempt_eqv.push(eqv);
            Some(eqv)
        } else {
            None
        }
    }

    fn add_timing(
        &mut self,
        attempt: &Attempt<'a>,
        timing: &'a AttemptTimingRow,
        eqv: Option<u64>,
    ) {
        let mut parked_ms = 0;
        let mut covered_ms = 0;
        let mut session_ms = 0;
        let mut verdict_ms = 0;
        for step in &timing.steps {
            let name = step.step.as_str();
            if name == "parked" {
                if !step.nested {
                    parked_ms += step.elapsed_ms;
                }
                continue;
            }
            if counts_toward_wall(step.nested) {
                covered_ms += step.elapsed_ms;
            }
            match (name, step.nested) {
                ("session", false) => session_ms += step.elapsed_ms,
                ("verdict", false) => verdict_ms += step.elapsed_ms,
                _ => {}
            }
            self.steps.entry((name, step.nested)).or_default().add(
                step,
                attempt.item(),
                attempt.number,
            );
        }
        // Mutant (`mutant_reflect_parked_in_wall`): keep parked time in the wall.
        let wall_ms = if bosun_mutant::mutant!("mutant_reflect_parked_in_wall") {
            timing.total_ms
        } else {
            timing.total_ms.saturating_sub(parked_ms)
        };
        self.wall_ms += wall_ms;
        self.parked_ms += parked_ms;
        self.other_ms += wall_ms.saturating_sub(covered_ms);
        self.slowest.push(ReflectAttempt {
            item: attempt.item().to_owned(),
            attempt: attempt.number,
            wall_ms,
            session_ms,
            verdict_ms,
            eqv,
        });
    }

    fn finish(mut self, repo: RepoRef, provider: &str, unit: u128) -> ReflectGroup {
        let timed_attempts = self.slowest.len() as u64;
        self.slowest.sort_unstable_by(|left, right| {
            right
                .wall_ms
                .cmp(&left.wall_ms)
                .then_with(|| left.item.cmp(&right.item))
                .then_with(|| left.attempt.cmp(&right.attempt))
        });
        self.slowest.truncate(5);
        let mut steps: Vec<_> = self
            .steps
            .into_iter()
            .map(|((step, nested), fold)| fold.finish(step, nested, self.wall_ms))
            .collect();
        steps.sort_unstable_by(|left, right| {
            right
                .total_ms
                .cmp(&left.total_ms)
                .then_with(|| left.step.cmp(&right.step))
                .then_with(|| left.nested.cmp(&right.nested))
        });
        // Mutant (`mutant_reflect_uncounted_is_zero`): show zero for a group with no messages.
        let tokens = (!self.attempt_eqv.is_empty()
            || bosun_mutant::mutant!("mutant_reflect_uncounted_is_zero"))
        .then(|| {
            let eqv = whole(self.tokens.cost().picodollars / unit);
            let [input, read, write, _] = self.tokens.0.map(|(tokens, _)| tokens);
            self.attempt_eqv.sort_unstable();
            ReflectTokens {
                eqv,
                by_category: self.tokens.categories(unit, eqv),
                cache_read_share_ppm: ppm(read, input + read + write),
                eqv_per_attempt_median: lower_median(&self.attempt_eqv),
                eqv_per_commit: eqv.checked_div(self.commits),
            }
        });
        ReflectGroup {
            repo,
            provider: provider.to_owned(),
            items: self.items.len() as u64,
            attempts: self.attempts,
            timed_attempts,
            wall_ms: self.wall_ms,
            parked_ms: self.parked_ms,
            other_ms: self.other_ms,
            steps,
            tokens,
            slowest: self.slowest,
        }
    }
}

/// Compute a reflection over the supplied histories, session messages and run commits.
#[must_use]
pub fn reflection(
    inputs: &Inputs<'_>,
    identity: &str,
    scope: Scope<'_>,
    repo_ref: impl Fn(&str) -> RepoRef,
) -> Reflect {
    let mut sessions: BTreeMap<Session<'_>, TokenFold> = BTreeMap::new();
    for row in inputs.usage {
        sessions
            .entry((&row.provider, &row.session))
            .or_default()
            .add(inputs.table, row);
    }
    let mut commits = BTreeMap::new();
    for row in inputs.run_commits {
        *commits
            .entry((row.item.0.as_str(), row.attempt, row.provider.as_str()))
            .or_insert(0) += 1;
    }
    let unit = u128::from(inputs.table.eqv(Cost::ZERO).reference_input());
    let mut groups: BTreeMap<_, Group<'_>> = BTreeMap::new();
    for attempt in attempts(inputs.histories, scope) {
        // Mutant (`mutant_reflect_providers_summed`): use one group per repository.
        let provider = if bosun_mutant::mutant!("mutant_reflect_providers_summed") {
            ""
        } else {
            attempt.provider
        };
        let group = groups
            .entry((attempt.history.item.repo.as_str(), provider))
            .or_default();
        group.items.insert(attempt.item());
        group.attempts += 1;
        group.commits += commits
            .get(&(attempt.item(), attempt.number, attempt.provider))
            .copied()
            .unwrap_or(0);
        let eqv = group.add_tokens(&attempt, &sessions, unit);
        if let Some(timing) = attempt.timing() {
            group.add_timing(&attempt, timing, eqv);
        }
    }
    Reflect {
        identity: identity.to_owned(),
        from_ms: scope.from_ms,
        to_ms: scope.to_ms,
        repo: scope.repo.map(&repo_ref),
        groups: groups
            .into_iter()
            .map(|((repo, provider), group)| group.finish(repo_ref(repo), provider, unit))
            .collect(),
    }
}

/// Read the attempts that start in scope, with their run transcripts and linked commits.
///
/// # Errors
///
/// A database error, or a stored value that does not read back.
pub async fn reflect(
    reader: &Reader,
    identity: &str,
    scope: Scope<'_>,
    repo_ref: impl Fn(&str) -> RepoRef,
) -> Result<Reflect, bosun_store::Error> {
    let histories = reader
        .item_histories_by_attempt_start(scope.from_ms, scope.to_ms, scope.repo)
        .await?;
    let mut sessions = BTreeSet::new();
    for attempt in attempts(&histories, scope) {
        sessions.extend(
            attempt
                .sessions()
                .map(|(provider, session)| (provider.to_owned(), session.to_owned())),
        );
    }
    let sessions: Vec<_> = sessions.into_iter().collect();
    let (table, usage) = reader.session_usage(&sessions).await?;
    let run_commits = reader
        .run_commits_by_attempt_start(scope.from_ms, scope.to_ms, scope.repo)
        .await?;
    let inputs = Inputs {
        table: &table,
        usage: &usage,
        calls: &[],
        histories: &histories,
        run_commits: &run_commits,
        documents: None,
    };
    Ok(reflection(&inputs, identity, scope, repo_ref))
}

#[cfg(test)]
mod tests;
