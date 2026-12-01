//! An attempt's tasks (#7, #59): the claim, the session, the verdict and the landing, and the
//! preconditions between them.

use super::{
    Arc, Claimed, Done, Effect, Event, ItemId, Loop, Repo, Signal, SpawnMode, State, Task, Write,
    blocking, census, checkout, claim, git, guards, landing, lookup, now_ms, outbox, park, session,
    sweep, timing, verdict, watch,
};

impl Loop {
    pub(super) fn start_claim(&mut self, effect: &Effect) {
        let config = self.config();
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        if cur.power.is_none() {
            match self
                .shared
                .deps
                .power
                .acquire("bosun is working on an item")
            {
                Ok(guard) => cur.power = Some(std::sync::Mutex::new(guard)),
                Err(e) => self
                    .shared
                    .trouble(format!("the power request failed: {e}")),
            }
        }
        let (kill, kill_rx) = watch::channel(Signal::Run);
        let shared = self.shared.clone();
        let card = cur.card.clone();
        let item = cur.item.id.clone();
        let key = effect.key.to_string();
        let done = self.done_tx.clone();
        // The attempt the claim leads to (#255); in worktree mode the worktrees' git counts too.
        let attempt = cur.item.attempts + 1;
        if let Some((repo, _)) = lookup(&config, &self.shared.options.repo) {
            let mut dirs = vec![repo.path.clone()];
            dirs.extend(repo.worktree.as_ref().map(|w| w.root.clone()));
            self.shared.deps.timings.count_git_in(dirs);
        }
        let handle = tokio::spawn(async move {
            let outcome = {
                let _t = shared
                    .deps
                    .timings
                    .span(&item, attempt, timing::Step::Claim);
                claim::claim(&shared, &config, card, &item, &key, attempt, kill_rx).await
            };
            let _ = done.send(Done::Claim { item, outcome });
        });
        if let Some(old) = cur.task.replace(Task { kill, handle }) {
            let _ = old.kill.send(Signal::Kill);
            old.handle.abort();
        }
    }

    /// `mutant_outbox_stop_on_outage`: waits until the item in flight has no write left in the
    /// outbox.
    pub(super) async fn wait_for_board(&self) {
        let Some(item) = self.current.as_ref().map(|c| c.item.id.clone()) else {
            return;
        };
        loop {
            match outbox::pending(&self.shared.deps.reader, &self.shared.options.repo).await {
                Ok(rows) if rows.iter().all(|r| r.item != item) => return,
                Err(_) => return,
                Ok(_) => tokio::time::sleep(self.shared.options.poll).await,
            }
        }
    }

    /// The hashes at claim differ from the configuration's now.
    pub(super) fn hashes_changed(&self, claimed: &Claimed) -> bool {
        if bosun_mutant::mutant!("mutant_loop_ignore_hash_change") {
            // Mutant: a change of the configuration or the policy goes unnoticed.
            return false;
        }
        let config = self.config();
        match claim::hashes(&config, &self.shared.options.repo) {
            Some((repo, policy)) => repo != claimed.repo_hash || policy != claimed.policy_hash,
            // The repository was removed from the configuration (#186): its item in flight
            // goes to Needs you (`config_changed`), its loop claims nothing new (`schedule`),
            // and the loop stops once the item has left it (`check_removed`, #10).
            // Mutant (`mutant_loop_removed_repo_keeps_item`): a removed repository counts as
            // unchanged.
            None => !bosun_mutant::mutant!("mutant_loop_removed_repo_keeps_item"),
        }
    }

    pub(super) async fn start_session(
        &mut self,
        attempt: u32,
        spawn: u32,
        mode: SpawnMode,
    ) -> Option<Event> {
        let cur = self.current.as_ref()?;
        let claimed = cur.claimed.clone()?;
        if self.hashes_changed(&claimed) {
            return Some(Event::ConfigChanged);
        }
        if cur.ignored.as_ref().is_none_or(|(n, _)| *n != attempt) {
            self.record_guards(attempt, &claimed).await;
        }
        self.start_session_task(attempt, spawn, mode, claimed, None)
            .await;
        None
    }

    /// Follows the session a previous daemon left running under its shim (#8, E3), found by
    /// crash recovery, as the item's session task: no checks, no spawn, no new run.
    pub(super) async fn start_attached(&mut self, attached: session::Attached) {
        let Some(claimed) = self.current.as_ref().and_then(|c| c.claimed.clone()) else {
            return;
        };
        let (attempt, spawn, mode) = (attached.run.attempt, attached.run.spawn, attached.run.mode);
        // The guard of recovery goes with the session, dropped once its credential is admitted.
        let recovering = self.recovering.take();
        self.start_session_task(attempt, spawn, mode, claimed, Some((attached, recovering)))
            .await;
    }

    /// Starts the task of a session: a new one, or the `attached` one of a previous daemon.
    pub(super) async fn start_session_task(
        &mut self,
        attempt: u32,
        spawn: u32,
        mode: SpawnMode,
        claimed: Arc<Claimed>,
        attached: Option<(session::Attached, Option<crate::agent::Recovering>)>,
    ) {
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let (kill, kill_rx) = watch::channel(Signal::Run);
        let shared = self.shared.clone();
        let config = self.config();
        let item = cur.item.id.clone();
        let done = self.done_tx.clone();
        // A blocking question the API recorded under this session's credential (#63).
        let on_blocking: Box<dyn Fn() + Send + Sync> = {
            let (done, item) = (done.clone(), item.clone());
            Box::new(move || {
                let _ = done.send(Done::Event {
                    item: item.clone(),
                    event: Event::Question { attempt },
                    failing: Vec::new(),
                    session: None,
                });
            })
        };
        let child = park::ChildSlot::default();
        let slot = child.clone();
        // The shim's deadman (E9): what is left of the item's wall-clock budget, the figure
        // the loop's own check compares ([`hold`]).
        let settings = session::claimed_settings(&claimed, &shared.options.repo, &config);
        let shim_cap = session::shim_cap(settings.budget_wall.value, self.active_time());
        let handle = tokio::spawn(async move {
            let run = session::Run {
                item: item.clone(),
                attempt,
                spawn,
                mode,
                child: slot,
                shim_cap,
            };
            // `None`: the session was detached at a graceful stop (E22); there is no event.
            let event = match attached {
                Some((attached, recovering)) => {
                    session::attach(
                        &shared,
                        &config,
                        &claimed,
                        &run,
                        attached,
                        kill_rx,
                        on_blocking,
                        recovering,
                    )
                    .await
                }
                None => {
                    session::session(&shared, &config, &claimed, &run, kill_rx, on_blocking).await
                }
            };
            let Some((event, session)) = event else {
                return;
            };
            // The session has ended: the process sweep runs before the item's next step (E12).
            sweep::after_session(&shared, &config, &item, attempt).await;
            let _ = done.send(Done::Event {
                item,
                event,
                failing: Vec::new(),
                session,
            });
        });
        self.set_task(kill, handle).await;
        if let Some(cur) = self.current.as_mut() {
            cur.child = child;
        }
    }

    /// Before the first session of `attempt`: records the ignored files (#59) and stores them
    /// with git's configuration at claim on the attempt's row, for crash recovery (#68). A
    /// snapshot that cannot be taken leaves none, and the attempt fails its preconditions.
    pub(super) async fn record_guards(&mut self, attempt: u32, claimed: &Claimed) {
        let shared = self.shared.clone();
        let Some(item) = self.current.as_ref().map(|c| c.item.id.clone()) else {
            return;
        };
        let _t = shared
            .deps
            .timings
            .span(&item, attempt, timing::Step::Guards);
        let path = claimed.workdir.clone();
        let ignored =
            match blocking(move || bosun_git::Ignored::capture(&bosun_git::Git::new(path))).await {
                Ok(ignored) => Arc::new(ignored),
                Err(e) => {
                    self.shared
                        .trouble(format!("the ignored files cannot be recorded: {e}"));
                    return;
                }
            };
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        cur.ignored = Some((attempt, ignored.clone()));
        let write = Write::AttemptGuards {
            item: cur.item.id.clone(),
            attempt,
            ignored_json: serde_json::Value::from(
                ignored.paths.iter().cloned().collect::<Vec<_>>(),
            )
            .to_string(),
            git_config_json: serde_json::Value::Object(
                claimed
                    .git_config
                    .files
                    .iter()
                    .map(|(path, digest)| {
                        (
                            path.to_string_lossy().into_owned(),
                            serde_json::Value::from(digest.clone()),
                        )
                    })
                    .collect(),
            )
            .to_string(),
        };
        if let Err(e) = self.shared.deps.writer.write(vec![write]).await {
            self.shared
                .trouble(format!("the guard snapshots cannot be stored: {e}"));
        }
    }

    pub(super) async fn start_verdict(&mut self, attempt: u32, run: u32) {
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some(claimed) = cur.claimed.clone() else {
            return;
        };
        // A re-run after a non-passing first run: a pass makes the attempt flaky.
        let rerun = cur
            .item
            .attempt
            .as_ref()
            .is_some_and(|a| a.first_run.is_some());
        let first_failing = rerun.then(|| cur.failing.clone());
        let unready = cur.item.unready;
        let (kill, kill_rx) = watch::channel(Signal::Run);
        let shared = self.shared.clone();
        let config = self.config();
        let item = cur.item.id.clone();
        let done = self.done_tx.clone();
        // The census (#7) follows a pass of the item's own commits, never a landing's
        // re-verdict of a rebased head.
        let census = (cur.item.state == State::Verifying)
            .then(|| lookup(&config, &self.shared.options.repo))
            .flatten()
            .and_then(|(repo, _)| repo.policy.census.clone())
            // Mutant (`mutant_loop_skip_census`): the census never runs.
            .filter(|_| !bosun_mutant::mutant!("mutant_loop_skip_census"));
        if let Some(census) = &census
            && let Some(cur) = self.current.as_mut()
            && !std::mem::replace(&mut cur.census_logged, true)
        {
            census::log_unknown_allowances(
                &self.shared.options.repo,
                &item,
                census,
                &claimed.snapshot.contract.allow_census,
            );
        }
        let handle = tokio::spawn(async move {
            let spec = verdict::Run {
                item: item.clone(),
                attempt,
                number: run,
                first_failing,
                unready,
            };
            let (mut event, failing) = {
                // Mutant (`mutant_timing_drops_verdict_step`): the verdict's span is never
                // recorded.
                let _t = (!bosun_mutant::mutant!("mutant_timing_drops_verdict_step")).then(|| {
                    shared
                        .deps
                        .timings
                        .span(&item, attempt, timing::Step::Verdict)
                });
                verdict::verdict(&shared, &config, &claimed, &spec, kill_rx).await
            };
            if let Some(census) = &census
                && let Event::Verdict {
                    result: bosun_core::RunResult::Pass,
                    ..
                } = event
                && let Some(dropped) =
                    census::after_pass(&shared, &claimed, census, &item, attempt, run).await
            {
                event = dropped;
            }
            let _ = done.send(Done::Event {
                item,
                event,
                failing,
                session: None,
            });
        });
        self.set_task(kill, handle).await;
    }

    /// Whether the item in flight runs in its own worktree (#8, E19).
    pub(super) fn worktree_mode(&self) -> bool {
        self.current
            .as_ref()
            .and_then(|c| c.claimed.as_ref())
            .is_some_and(|c| c.worktree.is_some())
    }

    /// Starts the landing task of `attempt` (worktree mode, [`landing`]).
    pub(super) async fn start_landing(&mut self, attempt: u32) {
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some(claimed) = cur.claimed.clone() else {
            return;
        };
        let (kill, kill_rx) = watch::channel(Signal::Run);
        let shared = self.shared.clone();
        let config = self.config();
        let item = cur.item.id.clone();
        let title = cur.card.title.clone();
        let card_number = cur.card.id.0;
        // The verdict run whose pass emitted this `Land`: it keys a conflict to this pass.
        let run = cur.item.attempt.as_ref().map_or(0, |a| a.run);
        let done = self.done_tx.clone();
        let streak = cur.rebased.clone();
        let handle = tokio::spawn(async move {
            let spec = landing::Spec {
                item: item.clone(),
                attempt,
                run,
                title,
                card: card_number,
            };
            let mut landed = {
                // Mutant (`mutant_timing_landing_untimed`): the landing task has no span.
                let _t = (!bosun_mutant::mutant!("mutant_timing_landing_untimed")).then(|| {
                    shared
                        .deps
                        .timings
                        .span(&item, attempt, timing::Step::Landing)
                });
                landing::land(&shared, &config, &claimed, &spec, kill_rx).await
            };
            if let Some(head) = landed.rebased.take() {
                // A verified head the verdict cannot record comes back rebased each time.
                let next = {
                    let mut slot = streak
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let next = landing::rebased_again(slot.as_ref(), attempt, &head);
                    *slot = Some(next.clone());
                    next
                };
                if next.refused() {
                    shared.trouble(format!(
                        "{item}: the landing is refused: the verified commit {head} cannot be \
                         recorded (reported rebased {} times)",
                        next.count
                    ));
                    landed.event = Some(Event::LandingRefused);
                }
            }
            if let Some(claimed) = landed.followed {
                let _ = done.send(Done::Followed {
                    item: item.clone(),
                    claimed: Arc::new(claimed),
                });
            }
            if let Some(event) = landed.event {
                let _ = done.send(Done::Event {
                    item,
                    event,
                    failing: Vec::new(),
                    session: None,
                });
            }
        });
        self.set_task(kill, handle).await;
    }

    /// The verdict's preconditions and guards, and a last look at the hashes.
    pub(super) async fn preconditions(&mut self, attempt: u32) -> Event {
        let shared = self.shared.clone();
        let Some(item) = self.current.as_ref().map(|c| c.item.id.clone()) else {
            return Event::Preconditions {
                attempt,
                passed: false,
            };
        };
        let _t = shared
            .deps
            .timings
            .span(&item, attempt, timing::Step::Preconditions);
        self.check_preconditions(attempt).await
    }

    /// [`Loop::preconditions`], untimed.
    pub(super) async fn check_preconditions(&mut self, attempt: u32) -> Event {
        let Some(cur) = self.current.as_ref() else {
            return Event::Preconditions {
                attempt,
                passed: false,
            };
        };
        let Some(claimed) = cur.claimed.clone() else {
            return Event::Preconditions {
                attempt,
                passed: false,
            };
        };
        if self.hashes_changed(&claimed) {
            return Event::ConfigChanged;
        }
        let config = self.config();
        let Some((repo, _)) = lookup(&config, &self.shared.options.repo) else {
            return Event::ConfigChanged;
        };
        let Some(ignored) = cur
            .ignored
            .as_ref()
            .filter(|(n, _)| *n == attempt)
            .map(|(_, ignored)| ignored.clone())
        else {
            self.shared.trouble(format!(
                "attempt {attempt} has no ignored-file snapshot; it fails its preconditions"
            ));
            let item = cur.item.id.clone();
            let why = "the ignored files were not recorded before the session".to_owned();
            return self.unchecked(&item, attempt, why).await;
        };
        let item = cur.item.id.clone();

        // Worktree mode: the user's checkout first (E4, E21), before anything else is looked at.
        if let Some(event) = self.checkout_guard(&item, attempt, &claimed, repo).await {
            return event;
        }

        // The guards first: a refusal is Needs you, whatever the preconditions say.
        let (guard_repo, guard_claimed) = (repo.clone(), claimed.clone());
        let refused = blocking(move || guards(&guard_repo, &guard_claimed, &ignored)).await;
        match refused {
            Ok(refusals) => {
                if let Some((guard, _)) = refusals.first() {
                    let guard = *guard;
                    let text: Vec<String> = refusals.iter().map(|(_, r)| r.to_string()).collect();
                    self.shared.trouble(format!(
                        "{item}: attempt {attempt} is refused before its verdict: {}",
                        text.join("; ")
                    ));
                    self.refused(&item, attempt, text).await;
                    return Event::Refused { attempt, guard };
                }
            }
            Err(e) => {
                let why = format!("the guards could not be checked: {e}");
                self.shared.trouble(why.clone());
                return self.unchecked(&item, attempt, why).await;
            }
        }

        self.git_preconditions(&item, attempt, claimed).await
    }

    /// The verdict preconditions of `bosun-git`. In worktree mode (E19) the verdict runs in a
    /// checkout of the commit, so what is left uncommitted is noted, not refused, and a rebase
    /// the session left stopped is aborted first ([`landing::abort_stale_rebase`]): its partial
    /// pick is never the head that is verified.
    pub(super) async fn git_preconditions(
        &self,
        item: &ItemId,
        attempt: u32,
        claimed: Arc<Claimed>,
    ) -> Event {
        let path = claimed.workdir.clone();
        if claimed.worktree.is_some()
            && let Err(e) = landing::abort_stale_rebase(&self.shared, item, path.clone()).await
        {
            let why = format!("the rebase left in the item's worktree cannot be aborted: {e}");
            self.shared.trouble(why.clone());
            return self.unchecked(item, attempt, why).await;
        }
        let runs = self.shared.deps.reader.runs(item).await.unwrap_or_default();
        let checked = {
            let item = item.clone();
            blocking(move || {
                // Mutant (`mutant_loop_pr_message_range_local_target`): the item's own commits
                // are counted from the user's local target in `pr` mode too.
                let from = claimed.worktree.as_ref().map(|wt| {
                    if bosun_mutant::mutant!("mutant_loop_pr_message_range_local_target") {
                        format!("refs/heads/{}", wt.target)
                    } else {
                        wt.base_ref.clone()
                    }
                });
                git::preconditions(&path, &claimed.base, &item, &runs, from.as_deref())
            })
            .await
        };
        if let Ok(checked) = &checked
            && !checked.uncommitted.is_empty()
        {
            self.note_uncommitted(item, attempt, &checked.uncommitted)
                .await;
        }
        match checked.map(|c| c.reasons) {
            Ok(reasons) if reasons.is_empty() => Event::Preconditions {
                attempt,
                passed: true,
            },
            Ok(reasons) => {
                let text: Vec<String> = reasons.iter().map(ToString::to_string).collect();
                crate::log::log!(
                    "bosund: repository {}: {item}: attempt {attempt} fails its preconditions: {}",
                    self.shared.options.repo,
                    text.join("; ")
                );
                self.refused(item, attempt, text).await;
                Event::Preconditions {
                    attempt,
                    passed: false,
                }
            }
            Err(e) => {
                let why = format!("the preconditions could not be checked: {e}");
                self.shared.trouble(why.clone());
                self.unchecked(item, attempt, why).await
            }
        }
    }

    /// Worktree mode (E4, E21): the user's checkout compared with its capture at claim. A
    /// refusal is `Refused` with `guard_checkout`; changed status lines are only reported;
    /// `None` when the attempt goes on to the other guards.
    pub(super) async fn checkout_guard(
        &self,
        item: &ItemId,
        attempt: u32,
        claimed: &Claimed,
        repo: &Repo,
    ) -> Option<Event> {
        let wt = claimed.worktree.as_ref()?;
        if bosun_mutant::mutant!("mutant_loop_skip_checkout_guard") {
            // Mutant (`mutant_loop_skip_checkout_guard`): the user's checkout is not compared.
            return None;
        }
        let (user, before) = (repo.path.clone(), wt.user.clone());
        let diff = match blocking(move || checkout::check(&user, &before)).await {
            Ok(diff) => diff,
            Err(e) => {
                let why = format!("the user's checkout could not be compared: {e}");
                self.shared.trouble(why.clone());
                return Some(self.unchecked(item, attempt, why).await);
            }
        };
        if !diff.warnings.is_empty() {
            self.shared.trouble(format!(
                "{item}: the user's checkout changed during attempt {attempt} (a warning, the \
                 item goes on): {}",
                diff.warnings.join("; ")
            ));
        }
        if diff.refusals.is_empty() {
            return None;
        }
        self.shared.trouble(format!(
            "{item}: attempt {attempt} is refused before its verdict: the user's checkout \
             changed: {}",
            diff.refusals.join("; ")
        ));
        let text = diff
            .refusals
            .iter()
            .map(|r| format!("the user's checkout changed: {r}"))
            .collect();
        self.refused(item, attempt, text).await;
        Some(Event::Refused {
            attempt,
            guard: bosun_core::Guard::Checkout,
        })
    }

    /// Stores why `attempt` was refused before its verdict (#137), in the daemon's words, before
    /// the event that fails it: the report, `bosun item` and the next attempt's prompt read
    /// them from the attempt's row.
    pub(super) async fn refused(&self, item: &ItemId, attempt: u32, reasons: Vec<String>) {
        if bosun_mutant::mutant!("mutant_executor_drop_precondition_reasons") {
            // Mutant: the reasons go to the log only.
            return;
        }
        let write = Write::AttemptRefusal {
            item: item.clone(),
            attempt,
            reasons,
        };
        if let Err(e) = self.shared.deps.writer.write(vec![write]).await {
            self.shared
                .trouble(format!("the reasons of the refusal cannot be stored: {e}"));
        }
    }

    /// Worktree mode: `paths` were left uncommitted by `attempt`. They are stored as the item's
    /// `uncommitted` note and reported once; the verdict does not see them.
    pub(super) async fn note_uncommitted(&self, item: &ItemId, attempt: u32, paths: &[String]) {
        self.shared.trouble(format!(
            "{item}: attempt {attempt} left {} uncommitted path(s) in its worktree, which the \
             verdict does not see: {}",
            paths.len(),
            paths.join(", ")
        ));
        let note = Write::ItemNote {
            item: item.clone(),
            kind: outbox::NOTE_UNCOMMITTED.to_owned(),
            body: serde_json::to_string(paths).unwrap_or_default(),
            at_ms: now_ms(),
        };
        if let Err(e) = self.shared.deps.writer.write(vec![note]).await {
            self.shared.trouble(format!(
                "the uncommitted paths of {item} cannot be stored: {e}"
            ));
        }
    }

    /// `attempt` fails its preconditions because they could not be checked: `why` is stored as
    /// its reason.
    pub(super) async fn unchecked(&self, item: &ItemId, attempt: u32, why: String) -> Event {
        self.refused(item, attempt, vec![why]).await;
        Event::Preconditions {
            attempt,
            passed: false,
        }
    }
}
