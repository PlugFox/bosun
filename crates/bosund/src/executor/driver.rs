//! The loop's frame (#7): its construction, its run, and the application of events and effects.

use super::{
    AbortOnDrop, Arc, BOARD_RETRY, BTreeMap, BTreeSet, Config, Ctx, Deps, Effect, EffectKind, End,
    Event, Instant, Item, ItemId, JoinHandle, Loop, Options, Reason, Rules, Shared, Signal, State,
    Stepped, Task, VecDeque, Write, board, breaker, events, hold, lookup, mpsc, now_ms, outbox,
    park, pulls, said, step, sweep, timing, watch, workspace,
};

impl Loop {
    #[cfg(test)]
    pub(crate) fn new(options: Options, deps: Deps, config: watch::Receiver<Arc<Config>>) -> Self {
        Self::with_worktrees(options, deps, config, Arc::default())
    }

    pub(crate) fn with_worktrees(
        options: Options,
        deps: Deps,
        config: watch::Receiver<Arc<Config>>,
        worktrees: Arc<workspace::Registry>,
    ) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let gaps = park::Gaps::new(options.poll);
        let control = deps.control.subscribe();
        let pace = board::Pace::new(options.idle_backoff, options.poll);
        // Raised before the API serves, so no call meets a credential not re-admitted yet as
        // unknown.
        let recovering = deps.credentials.recovering();
        let recovering = if bosun_mutant::mutant!("mutant_agent_recovering_never_ends") {
            // Mutant (`mutant_agent_recovering_never_ends`): the guard is leaked, never dropped.
            std::mem::forget(recovering);
            None
        } else {
            Some(recovering)
        };
        // Every tree the loop starts is guarded from the other loops' process sweeps.
        let deps = Deps {
            spawner: Arc::new(sweep::Tracking {
                inner: deps.spawner.clone(),
                live: deps.live.clone(),
            }),
            sessions: Arc::new(sweep::TrackingShim {
                inner: deps.sessions.clone(),
                live: deps.live.clone(),
            }),
            ..deps
        };
        let (presets_at_start, seat) = {
            let config = config.borrow();
            let configured = lookup(&config, &options.repo);
            // Mutant (`mutant_loop_presets_at_start`): lint and claim keep the startup presets.
            let presets_at_start = bosun_mutant::mutant!("mutant_loop_presets_at_start")
                .then(|| configured.map_or_else(BTreeMap::new, |(_, i)| i.presets.clone()));
            let seat = configured.map(|(repo, identity)| {
                deps.control.slot_join(
                    &repo.identity,
                    &options.repo,
                    repo.priority,
                    identity.sessions,
                )
            });
            (presets_at_start, seat)
        };
        Self {
            shared: Arc::new(Shared {
                options,
                deps,
                worktrees,
                presets_at_start,
            }),
            config,
            current: None,
            batch_check: None,
            done_tx,
            done_rx,
            cursor: None,
            lints: BTreeMap::new(),
            checked: None,
            refused: said::Said::default(),
            backoff: None,
            waiting: false,
            recovered: false,
            recovering,
            halted: false,
            gaps,
            watch: hold::Watch::default(),
            control,
            board: Arc::default(),
            restarts: BTreeSet::new(),
            absent: BTreeSet::new(),
            pace,
            pulls: pulls::Watch::default(),
            streak: breaker::Streak::default(),
            claimed_since_drained: None,
            known: None,
            gone_since: None,
            removed: false,
            seat,
            slot_wanted: false,
            slot_said: false,
        }
    }

    /// Runs until the store refuses a write other than a stale transition (the loop cannot
    /// record what it does any more; a stale transition costs its item only,
    /// [`Loop::stale_refused`]), the repository is removed from the configuration and nothing
    /// of it is in flight or waits to be sent ([`Loop::check_removed`], #10), or
    /// the configuration channel closes (the daemon stops). At a stop the task in flight is sent
    /// [`Signal::Detach`] and awaited: a session under its shim is left running for the next
    /// daemon (E22), anything else is killed. Aborting the task kills the child in flight: its
    /// container is dropped.
    #[cfg(test)]
    pub(crate) async fn run(self) {
        self.run_to_end().await;
    }

    /// As [`Loop::run`], saying why the loop ended: the registry starts a loop that ended
    /// because its repository was removed again when it is configured by then (#10).
    pub(crate) async fn run_to_end(mut self) -> End {
        // The drainer starts once crash recovery has read the board (#68).
        let mut drainer = None;
        let mut tick = tokio::time::interval(self.shared.options.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !self.halted && !self.removed {
            if drainer.is_none() && self.recovered {
                drainer = Some(AbortOnDrop(tokio::spawn(outbox::run(
                    self.shared.clone(),
                    self.board.clone(),
                    self.config.clone(),
                ))));
            }
            tokio::select! {
                Some(done) = self.done_rx.recv() => self.on_done(done).await,
                changed = self.config.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    self.on_config().await;
                }
                _ = tick.tick() => self.on_tick().await,
                Ok(()) = self.control.changed() => self.on_control().await,
            }
        }
        #[cfg(feature = "web")]
        self.shared
            .deps
            .blockers
            .set_ready(&self.shared.options.repo, None);
        self.stop_batch_check().await;
        // A graceful stop detaches (E22): a session under its shim goes on for the next daemon;
        // every other task is killed. A task killed already stays killed, and a loop the store
        // halted kills.
        let stop = if self.halted {
            Signal::Kill
        } else {
            Signal::Detach
        };
        if let Some(cur) = self.current.as_mut()
            && let Some(mut task) = cur.task.take()
        {
            task.kill.send_if_modified(|signal| {
                let running = *signal == Signal::Run;
                if running {
                    *signal = stop;
                }
                running
            });
            let _ = (&mut task.handle).await;
        }
        // A halted loop runs nothing more for its item, so it frees what the item holds: its
        // journal entry, this daemon's, would otherwise keep the leases while the daemon runs.
        // A graceful stop keeps them journalled for the next daemon (E22). A claim still in
        // flight released its own when it was killed.
        // Mutant (`mutant_loop_halt_keeps_leases`): a halted loop keeps them.
        if self.halted
            && !bosun_mutant::mutant!("mutant_loop_halt_keeps_leases")
            && let Some(cur) = &self.current
            && cur.claimed.as_ref().is_some_and(|c| c.worktree.is_some())
        {
            // No watch: the store is gone, so its notice could not be queued.
            self.release_leases(&cur.item.id, false).await;
        }
        if self.removed && !self.halted {
            End::Removed
        } else {
            End::Other
        }
    }

    pub(super) fn config(&self) -> Arc<Config> {
        self.config.borrow().clone()
    }

    pub(super) fn ctx(&self) -> Ctx {
        let config = self.config();
        let park_cap = if bosun_mutant::mutant!("mutant_loop_no_park_cap") {
            // Mutant: the configured cap of uncounted parks is not applied.
            u32::MAX
        } else {
            config.daemon.park_cap
        };
        let now_ms = self.shared.deps.clock.wall_ms();
        let mut rules = Rules {
            park_cap,
            ..Rules::default()
        };
        // The repository's own not-ready cap and backoff (#204), from the live configuration.
        if let Some((repo, _)) = lookup(&config, &self.shared.options.repo) {
            rules.unready_cap = repo.verdict.unready_cap;
            rules.unready_backoff_ms =
                i64::try_from(repo.verdict.unready_backoff.as_millis()).unwrap_or(i64::MAX);
        }
        Ctx {
            now_ms,
            hold: self.hold(now_ms),
            rules,
        }
    }

    /// Writes one arrow and publishes it. The row is written before any effect (#1).
    pub(super) async fn record(&self, stepped: &Stepped) -> Result<(), bosun_store::Error> {
        #[cfg(test)]
        if let Some(failpoint) = &self.shared.options.failpoint
            && let Some(e) = failpoint(&stepped.transition)
        {
            return Err(e);
        }
        let mut writes = vec![Write::Transition {
            stepped: stepped.clone(),
            at_ms: now_ms(),
        }];
        if stepped.transition.cause == Event::Landed.name()
            && let Some(candidate) = self.batch_check_candidate(stepped).await?
        {
            writes.push(candidate);
        }
        self.shared.deps.writer.write(writes).await?;
        self.board.wake();
        for body in events::transition(&stepped.item.id, &stepped.transition) {
            self.shared.publish(body);
        }
        Ok(())
    }

    /// Steps an item that is not in flight (a lint bounce, a cycle): its effects are board
    /// writes only, which the store queues with the row.
    pub(super) async fn bounce(&mut self, item: &Item, event: &Event) {
        let Some(stepped) = step(item, event, &self.ctx()) else {
            return;
        };
        if let Err(e) = self.record(&stepped).await {
            // A stale one sends the item to Needs you; the arrow of that is a bounce too, its
            // effects the board writes queued with its row.
            let _ = self.stale_refused(&stepped.item.id, e).await;
        }
    }

    /// The store refused a transition of `id` with `error` (#132). A stale transition (the
    /// loop's view of the item was older than its stored history) costs the item only: the
    /// refusal is logged and stored as the item's [`outbox::NOTE_STALE`] note, the item is read
    /// again, and [`Event::Stale`] is stepped from the stored item and recorded, so it goes to
    /// Needs you with the refusal in its comment. A stored item that cannot move (already Needs
    /// you, Done or Cancelled), or whose arrow is refused as stale again, is skipped: nothing
    /// more is written for it, and the stale arrow is never retried. A stored item with no row
    /// is skipped before anything is written for it. Any other refusal, of the transition or
    /// of what this writes and reads, halts the loop ([`Loop::halt`]).
    ///
    /// Returns `None` when the loop halts; else the stored item (`None` when it has no row)
    /// and the arrow [`Event::Stale`] took from it, recorded, whose effects the caller performs.
    pub(super) async fn stale_refused(
        &mut self,
        id: &ItemId,
        error: bosun_store::Error,
    ) -> Option<(Option<Item>, Option<Stepped>)> {
        let stale = if bosun_mutant::mutant!("mutant_loop_stale_on_any_refusal") {
            // Mutant (`mutant_loop_stale_on_any_refusal`): every refusal costs its item only.
            true
        } else {
            // Mutant (`mutant_loop_halt_on_stale`): a stale transition halts the loop too.
            matches!(error, bosun_store::Error::Stale(_))
                && !bosun_mutant::mutant!("mutant_loop_halt_on_stale")
        };
        if !stale {
            self.halt("a transition", &error.to_string());
            return None;
        }
        let error = error.to_string();
        // Read first: a note needs the item's row, and an item with none is skipped.
        let stored = match self.shared.deps.reader.item(id).await {
            Ok(Some(stored)) => stored.item,
            Ok(None) => {
                self.shared
                    .trouble(format!("{id}: {error}; the item has no row and is skipped"));
                return Some((None, None));
            }
            Err(e) => {
                self.halt("a read of the item", &e.to_string());
                return None;
            }
        };
        self.shared
            .trouble(format!("{id}: {error}; the item goes to Needs you"));
        let note = Write::ItemNote {
            item: id.clone(),
            kind: outbox::NOTE_STALE.to_owned(),
            body: error,
            at_ms: now_ms(),
        };
        if let Err(e) = self.shared.deps.writer.write(vec![note]).await {
            self.halt("the item's stale note", &e.to_string());
            return None;
        }
        let Some(stepped) = step(&stored, &Event::Stale, &self.ctx()) else {
            return Some((Some(stored), None));
        };
        match self.record(&stepped).await {
            Ok(()) => Some((Some(stored), Some(stepped))),
            // No third try: the item is skipped.
            Err(e @ bosun_store::Error::Stale(_)) => {
                self.shared
                    .trouble(format!("{id}: {e}; the item is skipped"));
                Some((Some(stored), None))
            }
            Err(e) => {
                self.halt("a transition", &e.to_string());
                None
            }
        }
    }

    /// The store failed `what`, a write or read the loop cannot go on without (a transition
    /// refused other than as stale, a note, an effect, a registration): the loop stops.
    pub(super) fn halt(&mut self, what: &str, error: &str) {
        self.shared
            .trouble(format!("the store refused {what}, the loop stops: {error}"));
        self.halted = true;
    }

    /// A board error of a poll or a claim (#5, #61). One that pauses the repository (the
    /// board does not match the configuration, the token lost a scope, another daemon claims
    /// on this board) holds every claim for [`BOARD_RETRY`], then the board is asked again; a
    /// rate limit holds them for the wait the server named; anything else is retried at the
    /// next poll.
    pub(super) fn board_error(&mut self, what: &str, error: &bosun_queue::QueueError) {
        let hold = if error.pauses_repository() {
            self.shared.trouble(format!(
                "{what}: {error}; the repository is paused, retried in {} min",
                BOARD_RETRY.as_secs() / 60
            ));
            Some(BOARD_RETRY)
        } else if let bosun_queue::QueueError::RateLimited(limit) = error {
            let now = u64::try_from(now_ms() / 1000).unwrap_or_default();
            let wait = limit.wait(now);
            self.shared
                .trouble(format!("{what}: {error}; waiting {} s", wait.as_secs()));
            Some(wait)
        } else {
            self.shared.trouble(format!("{what}: {error}"));
            None
        };
        if let Some(hold) = hold {
            self.backoff = Some(Instant::now() + hold);
        }
    }

    /// Applies `event` to the item in flight, then every event its effects produce at once.
    pub(super) async fn apply(&mut self, event: Event) {
        self.apply_session_end(event, None).await;
    }

    /// Applies a command guard end through the ordinary exit arrows. A repeated refusal
    /// consumes the attempt's crash retry allowance, and a resume is due immediately.
    pub(super) async fn apply_session_end(
        &mut self,
        event: Event,
        mut guard: Option<super::session::GuardEnd>,
    ) {
        use super::session::GuardEnd;

        let mut pending = VecDeque::from([event]);
        while let Some(event) = pending.pop_front() {
            let ctx = self.ctx();
            let Some(cur) = self.current.as_ref() else {
                return;
            };
            let guard = guard.take();
            let stepped = match guard {
                Some(guard) => guard.step(&cur.item, &event, ctx),
                None => step(&cur.item, &event, &ctx),
            };
            let Some(stepped) = stepped else {
                continue;
            };
            let finishing_attempt = cur.timing_attempt();
            if bosun_mutant::mutant!("mutant_loop_effect_before_transition") {
                // Mutant: the effects are performed first and the row written after.
                let follow = self
                    .perform(&stepped.transition.effects, finishing_attempt)
                    .await;
                if let Err(e) = self.record(&stepped).await {
                    self.halt("a transition", &e.to_string());
                    return;
                }
                if let Some(cur) = self.current.as_mut() {
                    cur.item = stepped.item.clone();
                }
                pending.extend(follow);
            } else {
                let before = cur.item.attempt.as_ref().map(|a| a.number);
                // If a restart or requeue clears the attempt, its worktree closes before
                // its timing is stored. A retry with the same worktree ends it here.
                let closes_worktree = stepped.item.attempt.is_none()
                    && cur.claimed.as_ref().is_some_and(|c| c.worktree.is_some());
                let recorded = {
                    let attempt = stepped
                        .item
                        .attempt
                        .as_ref()
                        .map_or(stepped.item.attempts + 1, |a| a.number);
                    let shared = self.shared.clone();
                    let _t = shared.deps.timings.span(
                        &stepped.item.id,
                        attempt,
                        timing::Step::StoreWrite,
                    );
                    self.record(&stepped).await
                };
                if let Err(e) = recorded {
                    self.refused_in_flight(e).await;
                    return;
                }
                if let Some(cur) = self.current.as_mut() {
                    cur.time_park(&stepped.item.state, ctx.now_ms, &self.shared.deps.timings);
                    cur.item = stepped.item.clone();
                }
                // A new attempt ends the one before it (#255).
                if let Some(before) = before
                    && stepped.item.attempt.as_ref().map(|a| a.number) != Some(before)
                    && !closes_worktree
                {
                    self.attempt_ended(&stepped.item.id, before).await;
                }
                pending.extend(
                    self.perform(&stepped.transition.effects, finishing_attempt)
                        .await,
                );
                if closes_worktree
                    && stepped.item.state.is_active()
                    && let Some(before) = before
                {
                    self.attempt_ended(&stepped.item.id, before).await;
                }
            }
            let state = stepped.item.state;
            // A parked item waits for its limit's reset, often for hours, holding nothing (E24):
            // its next session asks again, all or nothing ([`hold_leases`]).
            // Mutant (`mutant_loop_hold_leases_while_parked`): it keeps them while parked.
            if matches!(state, State::Parked(_))
                && !bosun_mutant::mutant!("mutant_loop_hold_leases_while_parked")
                && let Some(cur) = &self.current
                && cur.claimed.as_ref().is_some_and(|c| c.worktree.is_some())
            {
                self.release_leases(&cur.item.id, true).await;
            }
            if !state.is_active() {
                self.finish(finishing_attempt).await;
                return;
            }
            if guard == Some(GuardEnd::Resume) && matches!(state, State::Parked(_)) {
                pending.push_back(Event::Tick);
            }
        }
    }

    /// A transition of the item in flight was refused with `error` ([`Loop::stale_refused`]).
    /// Unless the loop halts, the stored item replaces the loop's view of it, the effects of the arrow
    /// [`Event::Stale`] took are performed (its child is killed), and the item leaves the loop
    /// ([`Loop::finish`]) whether it stepped or not: the loop is free for the next card.
    pub(super) async fn refused_in_flight(&mut self, error: bosun_store::Error) {
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let id = cur.item.id.clone();
        let attempt = cur.timing_attempt();
        let Some((stored, stepped)) = self.stale_refused(&id, error).await else {
            return;
        };
        let item = stepped.as_ref().map(|s| s.item.clone()).or(stored);
        if let (Some(cur), Some(item)) = (self.current.as_mut(), item) {
            cur.item = item;
        }
        if let Some(stepped) = stepped {
            // The arrow ends the item: what its effects would start next is dropped.
            let _ = self.perform(&stepped.transition.effects, attempt).await;
        }
        self.finish(attempt).await;
    }

    /// Performs `effects` in order; returns the events of those that complete at once.
    async fn perform(&mut self, effects: &[Effect], finishing_attempt: u32) -> Vec<Event> {
        let mut follow = Vec::new();
        for effect in effects {
            match effect.kind {
                EffectKind::Claim => {
                    // A restart claims again: the old attempt's work is set aside first.
                    self.before_claim(finishing_attempt).await;
                    self.start_claim(effect);
                }
                EffectKind::Spawn {
                    attempt,
                    spawn,
                    mode,
                } => {
                    if let Some(event) = self.start_session(attempt, spawn, mode).await {
                        follow.push(event);
                    }
                }
                EffectKind::Kill => {
                    // A blocking question's session gets its grace when the item leaves the
                    // loop ([`Loop::finish`]).
                    let question = self
                        .current
                        .as_ref()
                        .is_some_and(|c| c.item.state == State::NeedsYou(Reason::Question));
                    if !question
                        && let Some(task) = self.current.as_ref().and_then(|c| c.task.as_ref())
                    {
                        let _ = task.kill.send(Signal::Kill);
                    }
                }
                EffectKind::CheckPreconditions { attempt } => {
                    follow.push(self.preconditions(attempt).await);
                }
                EffectKind::RunVerdict { attempt, run } => self.start_verdict(attempt, run).await,
                // `local` landing (#7): nothing to push; the trailers are injected at commit
                // time (#59) and the report is the outbox's (#65), which landing never waits
                // for: an outage of the board never stops an item.
                // Worktree mode (#8, E19): the landing task rebases, verifies and delivers.
                EffectKind::Land { attempt } if self.worktree_mode() => {
                    self.start_landing(attempt).await;
                }
                EffectKind::Land { .. } => {
                    if bosun_mutant::mutant!("mutant_outbox_stop_on_outage") {
                        // Mutant: landing waits until the board has every write of the item.
                        self.wait_for_board().await;
                    }
                    follow.push(Event::Landed);
                }
                // Queued in the outbox with the transition; sent by the drainer.
                EffectKind::Project(_) | EffectKind::Comment(_) | EffectKind::Report => {}
            }
        }
        follow
    }

    /// Replaces the task in flight (the previous one has ended or is being killed).
    pub(super) async fn set_task(&mut self, kill: watch::Sender<Signal>, handle: JoinHandle<()>) {
        let Some(cur) = self.current.as_mut() else {
            handle.abort();
            return;
        };
        if let Some(mut old) = cur.task.replace(Task { kill, handle }) {
            let _ = old.kill.send(Signal::Kill);
            let _ = (&mut old.handle).await;
        }
    }
}
