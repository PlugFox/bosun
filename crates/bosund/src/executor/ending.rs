//! The end of an item and the loop's housekeeping (#7, #9): finishing, a task's report, the
//! tick, a removed repository and a sleep.

use bosun_store::AttemptTiming;

use super::{
    Arc, ClaimOutcome, Done, Duration, Event, EventBody, Instant, ItemId, ItemWorktree, Loop,
    Reason, Signal, State, Write, blocking, git, lookup, outbox, quarantine, timing,
};

impl Loop {
    /// The item left the loop: its task ends, the checkout goes back to the claim branch.
    pub(super) async fn finish(&mut self, attempt: u32) {
        let Some(mut cur) = self.current.take() else {
            return;
        };
        // The item left the loop: its session slot is given back (#9, #10).
        // Mutant (`mutant_loop_slot_kept`): the slot is never given back.
        if let Some(seat) = &self.seat
            && !bosun_mutant::mutant!("mutant_loop_slot_kept")
        {
            seat.release();
        }
        if let Some(mut task) = cur.task.take() {
            // A session that asked a blocking question may end on its own within its grace.
            let grace = if cur.item.state == State::NeedsYou(Reason::Question) {
                self.shared.options.question_grace
            } else {
                Duration::ZERO
            };
            if tokio::time::timeout(grace, &mut task.handle).await.is_err() {
                let _ = task.kill.send(Signal::Kill);
                let _ = (&mut task.handle).await;
            }
        }
        let done = matches!(cur.item.state, State::Done(_));
        // Mutant (`mutant_loop_release_before_teardown`): the leases go before the worktree's
        // teardown, which then runs under the shared build without them.
        if bosun_mutant::mutant!("mutant_loop_release_before_teardown")
            && cur.claimed.as_ref().is_some_and(|c| c.worktree.is_some())
        {
            self.release_leases(&cur.item.id, true).await;
        }
        if let Some(claimed) = &cur.claimed
            && let Some(wt) = &claimed.worktree
        {
            // Worktree mode: the worktree and its branch go. A Done item's work is on the
            // target (landing, #8); any other item's is kept in the clone under its aside ref.
            let aside = (!done).then_some(&cur.item.id);
            // The clone's offer of a landed commit goes whatever the item's end: a landing
            // killed while deferred, or one a crashed daemon left (#8, E14).
            if !bosun_mutant::mutant!("mutant_loop_keep_landing_ref") {
                let (clone, offered) = (wt.workspace.clone_path(), git::landing_ref(&cur.item.id));
                let dropped = blocking(move || {
                    bosun_git::Git::new(clone).run(&["update-ref", "-d", &offered], None)
                })
                .await;
                if let Err(e) = dropped {
                    self.shared.trouble(format!(
                        "{}: the landing ref cannot be removed: {e}",
                        cur.item.id
                    ));
                }
            }
            self.close_worktree(wt, Some((&cur.item.id, attempt)), aside)
                .await;
            // Its leases are held through its verdicts, its landing and its teardown (#8, E1):
            // until now.
            if !bosun_mutant::mutant!("mutant_loop_release_before_teardown") {
                self.release_leases(&cur.item.id, true).await;
            }
        } else if !done && let Some(claimed) = &cur.claimed {
            let config = self.config();
            if let Some((repo, _)) = lookup(&config, &self.shared.options.repo) {
                let path = repo.path.clone();
                let base = claimed.base.clone();
                let item = cur.item.id.clone();
                let attempt = cur.item.attempt.as_ref().map_or(0, |a| a.number);
                let shared = self.shared.clone();
                let _t = shared
                    .deps
                    .timings
                    .span(&item, attempt, timing::Step::SetAside);
                if let Err(e) = blocking(move || git::set_aside(&path, &base, &item)).await {
                    self.shared
                        .trouble(format!("the checkout could not be restored: {e}"));
                }
            }
        }
        drop(cur.power.take());
        // The item left the loop: its attempts end (#255).
        for (line, time) in self.shared.deps.timings.end_item(&cur.item.id) {
            self.record_timing(&cur.item.id, &line, &time).await;
        }
    }

    /// `attempt` of `item` has ended: log and store its timing (#255, #320).
    pub(super) async fn attempt_ended(&self, item: &ItemId, attempt: u32) {
        if let Some((line, time)) = self.shared.deps.timings.end(item, attempt) {
            self.record_timing(item, &line, &time).await;
        }
    }

    async fn record_timing(&self, item: &ItemId, line: &str, time: &timing::AttemptTime) {
        crate::log::log!("bosund: repository {}: {line}", self.shared.options.repo);
        // Mutant (`mutant_timing_record_not_written`): the loop only logs the timing.
        if bosun_mutant::mutant!("mutant_timing_record_not_written") {
            return;
        }
        let write = Write::AttemptTiming(AttemptTiming {
            item: item.clone(),
            attempt: time.attempt,
            total_ms: time.total_ms(),
            steps: time.step_sums(),
            at_ms: self.shared.deps.clock.wall_ms(),
        });
        if let Err(e) = self.shared.deps.writer.write(vec![write]).await {
            self.shared.trouble(format!(
                "{item}: the timing of attempt {} could not be stored: {e}",
                time.attempt
            ));
        }
    }

    /// Releases what `item` holds of the lease manager (#8); nothing happens when it holds
    /// nothing. With `watch`, each probed instance it held is watched by a spawned task until
    /// its probe passes again, and quarantined when it does not within its grace (#206); the
    /// task is never awaited here. The resources are the daemon's, not the repository's: a
    /// repository removed from the configuration since the claim (#186) is probed as the last
    /// poll that resolved it saw it.
    pub(super) async fn release_leases(&self, item: &ItemId, watch: bool) {
        let holder = crate::leases::Holder::Item(item.clone());
        let leases = &self.shared.deps.leases;
        let config = self.config();
        let found = lookup(&config, &self.shared.options.repo);
        let fallback = found.is_none();
        // Mutant (`mutant_loop_removed_repo_release_unwatched`): the configuration last seen
        // is not used.
        let known = self
            .known
            .as_ref()
            .filter(|_| !bosun_mutant::mutant!("mutant_loop_removed_repo_release_unwatched"))
            .map(|(repo, identity)| (repo, identity));
        let Some((repo, identity)) = found.or(known).filter(|_| watch) else {
            leases.release(&holder).await;
            return;
        };
        let since_ms = self.shared.deps.clock.wall_ms();
        let watched = leases
            .release_watched(&holder, &repo.identity, since_ms)
            .await;
        for (probed, grace) in watched {
            if fallback {
                crate::log::log!(
                    "bosund: repository {}: the repository is no longer configured; resource {} \
                     is watched with its configuration as last seen",
                    self.shared.options.repo,
                    probed.instance
                );
            }
            crate::log::log!(
                "bosund: repository {}: resource {} is watched after {item}'s lease ended: its \
                 probe has {}s to pass again",
                self.shared.options.repo,
                probed.instance,
                grace.as_secs()
            );
            let task = quarantine::watch(
                self.shared.clone(),
                repo.clone(),
                identity.clone(),
                item.clone(),
                probed,
                grace,
                since_ms,
            );
            // Mutant (`mutant_leases_watch_inline`): the loop awaits the watch.
            if bosun_mutant::mutant!("mutant_leases_watch_inline") {
                task.await;
            } else {
                tokio::spawn(task);
            }
        }
    }

    /// Closes the worktree of the item in flight (#8); `aside`: its work is kept first. What
    /// cannot be removed is quarantined and reported by the workspace; the loop goes on.
    pub(super) async fn close_worktree(
        &self,
        wt: &ItemWorktree,
        attempt: Option<(&ItemId, u32)>,
        aside: Option<&ItemId>,
    ) {
        let config = self.config();
        let Some((_, identity)) = lookup(&config, &self.shared.options.repo) else {
            self.shared.trouble(format!(
                "the worktree {} is not closed: the repository is no longer configured",
                wt.worktree.path.display()
            ));
            return;
        };
        wt.workspace
            .close(&self.shared, identity, &wt.worktree, attempt, aside, None)
            .await;
    }

    pub(super) async fn on_done(&mut self, done: Done) {
        // Before anything else: the breaker observes the session of its item, current or not.
        let done = self.observe_session(done).await;
        let item = match &done {
            Done::Claim { item, .. } | Done::Event { item, .. } | Done::Followed { item, .. } => {
                item.clone()
            }
        };
        if self.current.as_ref().is_none_or(|cur| cur.item.id != item) {
            // A claim confirmed after its item left the loop: nobody takes its worktree.
            if let Done::Claim {
                outcome: ClaimOutcome::Confirmed(claimed),
                ..
            } = done
                && let Some(wt) = &claimed.worktree
            {
                self.close_worktree(wt, None, Some(&item)).await;
                // The claim's leases, kept for a first session that never comes.
                self.release_leases(&item, true).await;
            }
            return;
        }
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        match done {
            Done::Claim { outcome, .. } => {
                let event = match outcome {
                    ClaimOutcome::Confirmed(claimed) => {
                        cur.claimed = Some(Arc::from(claimed));
                        Event::ClaimConfirmed
                    }
                    ClaimOutcome::Lost => Event::ClaimLost,
                    ClaimOutcome::Lint(findings) => {
                        if let Err(e) =
                            outbox::note_findings(&self.shared.deps.writer, &item, &findings).await
                        {
                            self.shared
                                .trouble(format!("the lint findings of {item}: {e}"));
                        }
                        self.shared.publish(EventBody::LintFindings {
                            repo: self.shared.options.repo.clone(),
                            card: item.to_string(),
                            findings,
                        });
                        Event::LintFailed
                    }
                    ClaimOutcome::Setup(e) => {
                        self.shared.trouble(format!(
                            "the worktree of {item} could not be made or set up: {e}"
                        ));
                        Event::SetupFailed
                    }
                    ClaimOutcome::Failed(e) => {
                        self.shared.trouble(format!("claiming {item} failed: {e}"));
                        self.backoff = Some(Instant::now() + Duration::from_mins(1));
                        Event::ClaimLost
                    }
                    // The card left the board meanwhile (#5): the item is cancelled.
                    ClaimOutcome::Board(e) if e.is_cancel() => {
                        self.shared
                            .trouble(format!("claiming {item}: {e}; cancelled"));
                        Event::User(bosun_core::UserCommand::Cancel)
                    }
                    ClaimOutcome::Board(e) => {
                        self.board_error(&format!("claiming {item}"), &e);
                        if self.backoff.is_none() {
                            self.backoff = Some(Instant::now() + Duration::from_mins(1));
                        }
                        Event::ClaimLost
                    }
                };
                self.apply(event).await;
            }
            Done::Event {
                event,
                failing,
                session,
                ..
            } => {
                // A not-ready run judged nothing: the failing tests of the first run that did
                // stay (#204).
                if matches!(event, Event::Verdict { result, .. } if result != bosun_core::RunResult::Unready)
                    && cur
                        .item
                        .attempt
                        .as_ref()
                        .is_some_and(|a| a.first_run.is_none())
                {
                    cur.failing = failing;
                }
                self.apply_session_end(event, session.and_then(|end| end.command_guard))
                    .await;
            }
            Done::Followed { claimed, .. } => {
                if cur.claimed.is_some() {
                    cur.claimed = Some(claimed);
                }
            }
        }
    }

    pub(super) async fn on_config(&mut self) {
        self.stop_batch_check().await;
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some(claimed) = cur.claimed.clone() else {
            return;
        };
        if self.hashes_changed(&claimed) {
            self.apply(Event::ConfigChanged).await;
        }
    }

    pub(super) async fn on_tick(&mut self) {
        if !self.recovered {
            self.recovered = self.recover().await;
            if self.recovered {
                // Recovery has ended; a session it re-attached took the guard already.
                self.recovering = None;
                // An item in flight at the restart keeps its session slot, even over the limit
                // (#9, #10). A loop that recovered nothing stays unknown until its first poll
                // ends, so no loop of the identity claims before every one has looked.
                if self.current.is_some()
                    && let Some(seat) = &self.seat
                    && let Some((repo, identity)) =
                        lookup(&self.config(), &self.shared.options.repo)
                {
                    // Mutant (`mutant_loop_slot_not_reseated`): the recovered item's seat is
                    // left idle, and another loop of the identity claims beside it.
                    if bosun_mutant::mutant!("mutant_loop_slot_not_reseated") {
                        seat.polled(repo.priority, identity.sessions, false);
                    } else {
                        seat.recovered(identity.sessions);
                    }
                }
            }
            return;
        }
        self.check_removed().await;
        if self.removed {
            return;
        }
        let clock = &self.shared.deps.clock;
        let gap = self.gaps.observe(clock.wall_ms(), clock.mono());
        if let Some(gap) = gap
            && !bosun_mutant::mutant!("mutant_loop_skip_wake_check")
        {
            // Mutant (`mutant_loop_skip_wake_check`): the child is not revalidated after a sleep.
            self.revalidate(gap).await;
        }
        self.watch_tick().await;
        self.poll_pull_requests().await;
        if self.halted {
            return;
        }
        // A lease whose holder is gone (E16): one of a `bosun with` command that ended.
        self.shared.deps.leases.release_stale();
        if let Some(cur) = self.current.as_ref() {
            if matches!(cur.item.state, State::Parked(_)) {
                self.apply(Event::Tick).await;
            }
            // The user's commands on the item in flight, and a card gone from the board (#106),
            // at the board's active pace.
            let now = self.shared.deps.clock.mono();
            if self.pace.due(now) && !bosun_mutant::mutant!("mutant_loop_no_midrun_poll") {
                // Mutant (`mutant_loop_no_midrun_poll`): the board is not read while an item is
                // in flight.
                self.sync_board().await;
                let (rate, wall) = self.quota();
                self.pace.polled(now, true, false, rate.as_ref(), wall);
            }
            return;
        }
        if self.waiting || self.backoff.is_some_and(|t| Instant::now() < t) {
            // A loop that claims nothing meanwhile holds no other loop of its identity back.
            self.end_poll(false);
            return;
        }
        let now = self.shared.deps.clock.mono();
        if !self.pace.due(now) {
            return;
        }
        let cursor = self.cursor.clone();
        self.schedule().await;
        let (rate, wall) = self.quota();
        // A loop that wants a session slot looks again at the active pace.
        self.pace.polled(
            now,
            self.current.is_some() || self.slot_wanted,
            self.cursor != cursor,
            rate.as_ref(),
            wall,
        );
    }

    /// Whether the repository is still configured (#10): a removed one's loop stops
    /// (`removed`) once nothing of it is in flight and its board writes are sent, or
    /// after [`crate::loops::REMOVED_GRACE_MS`] with the rest kept in the store. Configured
    /// again before that, it goes on.
    pub(super) async fn check_removed(&mut self) {
        let now = self.shared.deps.clock.wall_ms();
        if lookup(&self.config(), &self.shared.options.repo).is_some() {
            self.gone_since = None;
            return;
        }
        // Every tick, whatever the pace: the seat holds no claim of the identity back while the
        // loop waits to end.
        self.end_poll(false);
        let repo = &self.shared.options.repo;
        let since = *self.gone_since.get_or_insert(now);
        let pending = match outbox::pending(&self.shared.deps.reader, repo).await {
            Ok(rows) => rows.len(),
            Err(e) => {
                self.shared
                    .trouble(format!("the outbox cannot be read: {e}"));
                return;
            }
        };
        if crate::loops::may_end(Some(since), self.current.is_some(), pending, now) {
            self.removed = true;
            let rest = if pending > 0 {
                format!("; {pending} board writes wait until it is configured again")
            } else {
                String::new()
            };
            crate::log::log!(
                "bosund: repository {repo} is removed from the configuration and nothing of it \
                 is in flight: its loop stops{rest}"
            );
        }
    }

    /// The board's quota as last seen, and the Unix seconds now, for [`board::Pace`].
    pub(super) fn quota(&self) -> (Option<bosun_queue::RateLimit>, u64) {
        let wall = self.shared.deps.clock.wall_ms() / 1000;
        (
            self.shared.deps.queue.rate_limit(),
            u64::try_from(wall).unwrap_or_default(),
        )
    }

    /// After a sleep: the running session's child is revalidated by its pid and start time
    /// (#7, Parking). A dead one is a crash of the attempt, which the machine retries once
    /// uncounted; its task is stopped, so its own late report is stale.
    pub(super) async fn revalidate(&mut self, gap: Duration) {
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let recorded = *cur
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (Some(key), State::Running, Some(attempt)) =
            (recorded, cur.item.state, cur.item.attempt.as_ref())
        else {
            return;
        };
        let (number, spawn) = (attempt.number, attempt.spawn);
        let alive = self.shared.deps.alive.clone();
        if blocking(move || alive(key)).await {
            crate::log::log!(
                "bosund: repository {}: woke after {} s; the session of {} still runs",
                self.shared.options.repo,
                gap.as_secs(),
                cur.item.id
            );
            return;
        }
        self.shared.trouble(format!(
            "woke after {} s; the session of {} died: a crash of attempt {number}",
            gap.as_secs(),
            cur.item.id
        ));
        if let Some(mut task) = cur.task.take() {
            let _ = task.kill.send(Signal::Kill);
            let _ = (&mut task.handle).await;
        }
        self.apply(Event::Exited {
            attempt: number,
            spawn,
            exit: bosun_core::Exit::Crash,
            text: String::new(),
        })
        .await;
    }
}
