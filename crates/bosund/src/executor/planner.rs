//! The poll (#7, #9): the plan, the slots, the lint and the claim of the next card.

use super::{
    Arc, BTreeMap, BTreeSet, Card, Column, Config, Current, Event, EventBody, Identity, Instant,
    Item, ItemId, Linted, Loop, NewItem, Repo, State, StoredItem, Write, blocking, claim, commands,
    health, identity, item_id, lint_resources, lookup, now_ms, outbox, park, probe_names, pulls,
    timing,
};

impl Loop {
    /// One poll: [`Loop::plan_and_claim`], then its end told to the session slots (#9, #10):
    /// every return of it ends the poll, and only a claim the slots alone refused leaves the
    /// loop wanting one.
    pub(super) async fn schedule(&mut self) {
        self.slot_wanted = false;
        #[cfg(feature = "web")]
        self.shared
            .deps
            .blockers
            .set_ready(&self.shared.options.repo, None);
        self.plan_and_claim().await;
        // Mutant (`mutant_loop_want_forgotten`): a poll the slots refused does not want one,
        // and a lower loop claims the next free slot first.
        let wanted = self.slot_wanted && !bosun_mutant::mutant!("mutant_loop_want_forgotten");
        self.end_poll(wanted);
    }

    /// Tells the session slots a poll ended, wanting a slot or not. When the repository is no
    /// longer configured (#10), the seat is told idle ([`crate::slots::Seat::idle`]): a seat
    /// `Starting` (released by an item that went to Needs you) or `Wanting` becomes `Idle`, with
    /// the priority and limit it last had, so the loop holds none of its identity's other
    /// repositories back while it waits to end; a `Held` seat keeps its slot until its item
    /// leaves the loop (`finish`). Configured again, the next poll sets it as usual.
    pub(super) fn end_poll(&mut self, wanted: bool) {
        if !wanted {
            self.slot_said = false;
        }
        let Some(seat) = &self.seat else {
            return;
        };
        if let Some((repo, identity)) = lookup(&self.config(), &self.shared.options.repo) {
            seat.polled(repo.priority, identity.sessions, wanted);
        } else if !bosun_mutant::mutant!("mutant_loop_removed_seat_frozen") {
            // Mutant (`mutant_loop_removed_seat_frozen`): the seat keeps the state it had, and
            // a released one holds every other loop of the identity back until this one ends.
            seat.idle();
        }
    }

    /// Asks for a session slot for a claim (#9, #10): `false` when the slots refuse, logged
    /// once per wait.
    pub(super) fn take_slot(&mut self, repo: &Repo, identity: &Identity, card: &Card) -> bool {
        let Some(seat) = &self.seat else {
            // A loop that started unconfigured has no seat: nothing of the identity to wait for.
            return true;
        };
        // Mutant (`mutant_loop_slot_ungated`): the loop claims without a slot.
        if bosun_mutant::mutant!("mutant_loop_slot_ungated") {
            return true;
        }
        // Mutant (`mutant_loop_limit_fixed_at_one`): the configured limit is ignored.
        let limit = if bosun_mutant::mutant!("mutant_loop_limit_fixed_at_one") {
            1
        } else {
            identity.sessions
        };
        if seat.take_for(repo.priority, limit, card.id.0) {
            self.slot_said = false;
            return true;
        }
        self.slot_wanted = true;
        if !self.slot_said {
            self.slot_said = true;
            let (held, limit) = self
                .shared
                .deps
                .control
                .slots_of(&repo.identity)
                .map_or((0, limit), |v| (v.held, v.limit));
            crate::log::log!(
                "bosund: repository {}: waits for a session slot of identity {} ({held} of \
                 {limit} in use)",
                self.shared.options.repo,
                repo.identity
            );
        }
        false
    }

    /// Polls the board and claims the next card, bouncing those that fail lint.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn plan_and_claim(&mut self) {
        let config = self.config();
        let repo_name = self.shared.options.repo.clone();
        // A repository removed from the configuration claims nothing new (#186): its item in
        // flight went to Needs you (`hashes_changed`), and its loop stops once that item has
        // left it and its board writes are sent (`check_removed`, #10).
        let Some((repo, identity)) = lookup(&config, &repo_name) else {
            return;
        };
        #[cfg(feature = "web")]
        let observation = self.ready_poll(&config, repo).await;
        self.known = Some((repo.clone(), identity.clone()));
        let Some(commands::Synced { changes, stored }) = self.sync_board().await else {
            return;
        };
        if stored.values().any(|s| s.item.state.is_active()) {
            // Recovery made the item in flight current; another one is not the loop's to guess.
            self.waiting = true;
            self.no_probe_this_poll();
            self.shared.trouble(
                "an item is in flight that the loop does not run; the repository waits for the \
                 user",
            );
            return;
        }

        let on_board: BTreeSet<u64> = changes.cards.iter().map(|c| c.id.0).collect();
        let mut cards = Vec::new();
        let mut bounced = Vec::new();
        let mut providers: BTreeMap<ItemId, Vec<String>> = BTreeMap::new();
        for card in &changes.cards {
            let id = item_id(&repo_name, card.id);
            let free = stored.get(&id).is_none_or(|s| s.item.state == State::Ready);
            // A closed issue is never claimed (#111).
            let ready = card.column == Column::Ready && free && !card.closed;
            let linted = if ready {
                Some(self.lint(card, (&config, repo, identity), &on_board).await)
            } else {
                None
            };
            let blockers = if let Some(linted) = linted {
                if !linted.claimable {
                    bounced.push((card.clone(), linted.findings));
                    continue;
                }
                // Mutant (`mutant_loop_hold_before_provider`): the holds are checked for the
                // default provider, whatever the card's.
                let candidates = if bosun_mutant::mutant!("mutant_loop_hold_before_provider") {
                    vec![super::DEFAULT_PROVIDER.to_owned()]
                } else {
                    linted.candidates.into_iter().map(|c| c.provider).collect()
                };
                providers.insert(id.clone(), candidates);
                linted.blockers
            } else {
                card.blocked_by.clone()
            };
            cards.push(bosun_core::Card {
                item: id,
                repo: repo_name.clone(),
                ready,
                blocked_by: blockers
                    .into_iter()
                    .map(|b| item_id(&repo_name, b))
                    .collect(),
            });
        }
        let Some(unmerged) = self.unmerged(repo).await else {
            return;
        };
        let satisfied: BTreeSet<ItemId> = stored
            .values()
            .filter(|s| matches!(s.item.state, State::Done(_)))
            .filter(|s| !pulls::waits_for_merge(s.item.state, unmerged.contains(&s.item.id)))
            .map(|s| s.item.id.clone())
            .collect();
        let now = self.shared.deps.clock.wall_ms();
        let control = &self.shared.deps.control;
        control.set_providers(&repo_name, providers.values().flatten().cloned().collect());
        let plan_gates = self.plan_gates(now);
        let mut plan = bosun_core::plan(&cards, &satisfied, &plan_gates, now);
        let held = self.held_by_provider(&providers, now);
        if !held.is_empty() {
            for card in &mut cards {
                if held.contains(&card.item) {
                    card.ready = false;
                }
            }
            plan.claim = bosun_core::plan(&cards, &satisfied, &plan_gates, now).claim;
        }
        // Published before the bounces below are written, so a Needs-you comment rendered for
        // one of them already names the cards waiting on it (the bounces change no blocker's
        // `satisfied`).
        // Mutant (`mutant_loop_blockers_unpublished`): the plan's waiting cards are ignored.
        if !bosun_mutant::mutant!("mutant_loop_blockers_unpublished") {
            self.shared
                .deps
                .blockers
                .set(&repo_name, plan.blocked.clone());
        }
        // A waiting card gets its row, so `item.get` answers for it.
        for waiting in &plan.blocked {
            if stored.contains_key(&waiting.item) {
                continue;
            }
            let Some(card) = changes
                .cards
                .iter()
                .find(|c| item_id(&repo_name, c.id) == waiting.item)
            else {
                continue;
            };
            if !self.register(repo, card, &waiting.item).await {
                return;
            }
        }
        for (card, findings) in bounced {
            let id = item_id(&repo_name, card.id);
            if !self.register(repo, &card, &id).await {
                return;
            }
            // Stored before the bounce queues its comment: a comment still pending when the
            // daemon restarts is posted with them (#111).
            if let Err(e) = outbox::note_findings(&self.shared.deps.writer, &id, &findings).await {
                self.halt("the lint findings", &e);
                return;
            }
            self.shared.publish(EventBody::LintFindings {
                repo: repo_name.clone(),
                card: id.to_string(),
                findings,
            });
            let item = stored
                .get(&id)
                .map_or_else(|| Item::new(id.clone()), |s| s.item.clone());
            self.bounce(&item, &Event::LintFailed).await;
        }
        for id in &plan.cycles {
            let Some(card) = changes
                .cards
                .iter()
                .find(|c| item_id(&repo_name, c.id) == *id)
            else {
                continue;
            };
            if !self.register(repo, card, id).await {
                return;
            }
            let item = stored
                .get(id)
                .map_or_else(|| Item::new(id.clone()), |s| s.item.clone());
            self.bounce(&item, &Event::Cycle).await;
        }
        let Some(next) = plan.claim.first() else {
            self.shared
                .deps
                .blockers
                .set_probing(&repo_name, Vec::new());
            // Not drained while a card waits on its candidates' accounts.
            if held.is_empty() && self.gates(now).hold(&repo_name, now).is_none() {
                self.ready_drained().await;
            }
            #[cfg(feature = "web")]
            self.observe_ready(observation, &plan.blocked, None);
            return;
        };
        let Some(card) = changes
            .cards
            .iter()
            .find(|c| item_id(&repo_name, c.id) == *next)
        else {
            self.no_probe_this_poll();
            return;
        };
        let ready = {
            let shared = self.shared.clone();
            let _t = shared
                .deps
                .timings
                .span(next, 0, timing::Step::ReadyToClaim);
            self.ready_to_claim(repo, identity).await
        };
        match ready {
            Err(e) => {
                // Cleared before the refusal is told: no probe runs while the claim is refused.
                self.no_probe_this_poll();
                // Mutant (`mutant_loop_claim_refusal_every_poll`): every refusal is logged.
                if self.refused.first(&e)
                    || bosun_mutant::mutant!("mutant_loop_claim_refusal_every_poll")
                {
                    self.shared.trouble(e);
                }
                return;
            }
            // Mutant (`mutant_loop_refusal_kept_after_a_pass`): the last refusal is kept across
            // a claim that passed, so the same refusal later is not said.
            Ok(()) if bosun_mutant::mutant!("mutant_loop_refusal_kept_after_a_pass") => {}
            Ok(()) => self.refused.clear(),
        }
        // The probes of what the card would lease (#8): a failing one keeps it in Ready, and
        // the next claimable card of a new plan is tried the same way.
        let (mut next, mut card) = (next.clone(), card);
        let mut probing = Vec::new();
        // Mutant (`mutant_loop_skip_probe`): the loop claims without probing.
        while !bosun_mutant::mutant!("mutant_loop_skip_probe") {
            let needs = self
                .lints
                .get(&card.id.0)
                .map_or_else(Vec::new, |l| l.needs.clone());
            let names = probe_names(&needs, repo);
            let Some(failing) = health::check(&self.shared, repo, identity, &names, &next).await
            else {
                break;
            };
            health::tell(&self.shared, repo, &next, &failing).await;
            probing.push(crate::blockers::ProbeWait {
                item: next.clone(),
                resource: failing.resource,
                streak: failing.streak,
            });
            if let Some(waits) = cards.iter_mut().find(|c| c.item == next) {
                waits.ready = false;
            }
            // Mutant (`mutant_loop_probe_holds_the_repository`): the poll ends at the first
            // failing probe, so no other card is claimed while it fails.
            let again = if bosun_mutant::mutant!("mutant_loop_probe_holds_the_repository") {
                None
            } else {
                let plan = bosun_core::plan(&cards, &satisfied, &self.plan_gates(now), now);
                plan.claim.first().and_then(|n| {
                    changes
                        .cards
                        .iter()
                        .find(|c| item_id(&repo_name, c.id) == *n)
                        .map(|c| (n.clone(), c))
                })
            };
            let Some((n, c)) = again else {
                // Not drained: the cards that wait on a probe are still Ready.
                self.wait_on_probes(repo, &changes.cards, &stored, probing)
                    .await;
                return;
            };
            (next, card) = (n, c);
        }
        if !self
            .wait_on_probes(repo, &changes.cards, &stored, probing)
            .await
        {
            return;
        }
        let control = self.shared.deps.control.clone();
        let _claim_lock = control.lock_claims(&repo_name).await;
        let admission = control.admission(&repo.identity);
        let _admission = admission.read().await;
        // A manual pause may have arrived while readiness and probes were being checked.
        if control.manually_paused(&repo.identity, &repo_name) {
            return;
        }
        // The session slots of the identity (#9, #10): refused, the card stays in Ready with
        // nothing written, and the loop wants the next free slot.
        if !self.take_slot(repo, identity, card) {
            #[cfg(feature = "web")]
            self.observe_ready(observation, &plan.blocked, Some(card.id.0));
            return;
        }
        let next = &next;
        if !self.register(repo, card, next).await {
            return;
        }
        let item = stored
            .get(next)
            .map_or_else(|| Item::new(next.clone()), |s| s.item.clone());
        self.current = Some(Current {
            item,
            card: card.clone(),
            claimed: None,
            task: None,
            power: None,
            failing: Vec::new(),
            child: park::ChildSlot::default(),
            parked_since_ms: None,
            ignored: None,
            rebased: Arc::default(),
            census_logged: false,
        });
        self.claimed_since_drained = Some((next.clone(), now_ms()));
        self.apply(Event::Claim).await;
        control.after_claim(&repo.identity);
    }

    #[cfg(feature = "web")]
    async fn ready_poll(
        &self,
        config: &Arc<Config>,
        repo: &Repo,
    ) -> Option<crate::blockers::ReadyPoll> {
        let control_revision = self.shared.deps.control.revision();
        // External boards have no local revision to compare. Expire all observations so that
        // a stalled loop cannot offer a candidate indefinitely.
        let expires =
            Instant::now() + (self.shared.options.poll * 3).max(std::time::Duration::from_secs(45));
        let board_revision = if matches!(repo.queue, Some(bosun_config::Queue::Board)) {
            Some(
                self.shared
                    .deps
                    .reader
                    .ready_board_revision(&self.shared.options.repo)
                    .await
                    .ok()?,
            )
        } else {
            None
        };
        Some(crate::blockers::ReadyPoll {
            config: config.clone(),
            control_revision,
            board_revision,
            expires,
            candidate: None,
            dependencies: Vec::new(),
        })
    }

    #[cfg(feature = "web")]
    fn observe_ready(
        &self,
        poll: Option<crate::blockers::ReadyPoll>,
        blocked: &[bosun_core::Blocked],
        candidate: Option<u64>,
    ) {
        if let Some(mut poll) = poll {
            poll.dependencies = blocked
                .iter()
                .filter_map(|blocked| outbox::card_of(&blocked.item).map(|card| card.0))
                .take(20)
                .collect();
            poll.candidate = candidate;
            self.shared
                .deps
                .blockers
                .set_ready(&self.shared.options.repo, Some(poll));
        }
    }

    /// Nothing is claimable: queues the `ready_drained` notice (#9) if the loop claimed an item
    /// since it last queued one, keyed by the last item it claimed and the time of that claim:
    /// the same item claimed again (back in Ready) drains the column again, and that is a new
    /// notice. A loop that never claimed, and every idle poll after the first, queues nothing.
    pub(super) async fn ready_drained(&mut self) {
        // Mutant (`mutant_loop_no_drained_notice`): a drained Ready column queues nothing.
        if bosun_mutant::mutant!("mutant_loop_no_drained_notice") {
            return;
        }
        let Some((last, claimed_ms)) = self.claimed_since_drained.take() else {
            return;
        };
        let repo = self.shared.options.repo.clone();
        // Mutant (`mutant_loop_drained_key_per_item`): the key names the item only, so a second
        // drain after the same item's claim is deduplicated away.
        let key = if bosun_mutant::mutant!("mutant_loop_drained_key_per_item") {
            format!("ready_drained:{repo}/{last}")
        } else {
            format!("ready_drained:{repo}/{last}/{claimed_ms}")
        };
        let notice = bosun_store::NewNotice {
            key,
            event: "ready_drained".to_owned(),
            repo,
            item: Some(last.to_string()),
            facts: std::collections::BTreeMap::from([("item".to_owned(), last.to_string())]),
            at_ms: now_ms(),
        };
        if let Err(e) = self
            .shared
            .deps
            .writer
            .write(vec![Write::NoticeQueued(notice)])
            .await
        {
            self.shared.trouble(format!(
                "the notice of the drained Ready column cannot be queued: {e}"
            ));
        }
    }

    /// A poll that read the board but returns before its probes (an item the loop does not run
    /// is in flight, the card to claim is not on the board, the check before a claim refused):
    /// the list of cards waiting on a probe
    /// (#221) is cleared, since no probe of this poll keeps it current and the one it names may
    /// have recovered. A poll that read nothing (the board or the pull requests unreadable)
    /// keeps the last list, as it keeps every other fact of the last poll.
    pub(super) fn no_probe_this_poll(&self) {
        // Mutant (`mutant_loop_probing_kept_on_early_return`): the early returns keep the list.
        if bosun_mutant::mutant!("mutant_loop_probing_kept_on_early_return") {
            return;
        }
        self.shared
            .deps
            .blockers
            .set_probing(&self.shared.options.repo, Vec::new());
    }

    /// Publishes `probing`, the cards of the repository that wait on a failing probe, and
    /// gives each one not stored yet its row, so `item.get` answers for it; `false` when the
    /// store refused (the loop halts).
    pub(super) async fn wait_on_probes(
        &mut self,
        repo: &Repo,
        on_board: &[Card],
        stored: &BTreeMap<ItemId, StoredItem>,
        probing: Vec<crate::blockers::ProbeWait>,
    ) -> bool {
        let name = self.shared.options.repo.clone();
        let items: Vec<ItemId> = probing.iter().map(|w| w.item.clone()).collect();
        self.shared.deps.blockers.set_probing(&name, probing);
        for id in &items {
            if stored.contains_key(id) {
                continue;
            }
            let Some(card) = on_board.iter().find(|c| item_id(&name, c.id) == *id) else {
                continue;
            };
            if !self.register(repo, card, id).await {
                return false;
            }
        }
        true
    }

    /// Records the item of `card`; `false` when the store refused (the loop halts).
    pub(super) async fn register(&mut self, repo: &Repo, card: &Card, id: &ItemId) -> bool {
        let write = Write::Item(NewItem {
            item: id.clone(),
            name: self.shared.options.repo.clone(),
            repo: repo.key.clone(),
            card_key: Some(card.id.to_string()),
            at_ms: now_ms(),
        });
        if let Err(e) = self.shared.deps.writer.write(vec![write]).await {
            self.halt("the item's row", &e.to_string());
            return false;
        }
        true
    }

    /// Repository-wide gates for the plan. The limit and reserve are checked per card in
    /// [`Loop::held_by_provider`].
    fn plan_gates(&self, now: i64) -> bosun_core::Gates {
        bosun_core::Gates {
            limit_until_ms: None,
            reserve: false,
            ..self.gates(now)
        }
    }

    /// The cards for which every candidate is held at `now`.
    fn held_by_provider(
        &self,
        providers: &BTreeMap<ItemId, Vec<String>>,
        now: i64,
    ) -> BTreeSet<ItemId> {
        let repo = &self.shared.options.repo;
        let Some(identity) = self.identity_name() else {
            return BTreeSet::new();
        };
        let control = &self.shared.deps.control;
        providers
            .iter()
            .filter(|(_, candidates)| {
                !candidates.iter().enumerate().any(|(index, provider)| {
                    // Mutant (`mutant_loop_held_by_first_candidate`): only the first can be free.
                    // Mutant (`mutant_loop_fallback_ignores_holds`): fallbacks are always free.
                    if index > 0 && bosun_mutant::mutant!("mutant_loop_held_by_first_candidate") {
                        return false;
                    }
                    (index > 0 && bosun_mutant::mutant!("mutant_loop_fallback_ignores_holds"))
                        || super::provider::is_free(control, &identity, repo, provider, now)
                })
            })
            .map(|(item, _)| item.clone())
            .collect()
    }

    /// The static lint of a Ready card, cached until its body or its labels change or the
    /// configuration is reloaded: a provider's refusal reads the repository and its identity
    /// (an identity that gains `codex_home` makes a refused Codex card claimable, #299).
    pub(super) async fn lint(
        &mut self,
        card: &Card,
        (config, repo, identity): (&Arc<Config>, &Repo, &Identity),
        on_board: &BTreeSet<u64>,
    ) -> Linted {
        if let Some(cached) = self.lints.get(&card.id.0)
            && cached.body == card.body
            // The configuration the lint read: a reload sends a new one.
            && Arc::ptr_eq(&cached.config, config)
            // Mutant (`mutant_loop_lint_cache_ignores_labels`): the cache compares the body
            // only, so a label edit alone keeps a stale lint.
            && (cached.labels == card.labels
                || bosun_mutant::mutant!("mutant_loop_lint_cache_ignores_labels"))
        {
            return cached.clone();
        }
        let shared = self.shared.clone();
        let _t = shared.deps.timings.span(
            &item_id(&self.shared.options.repo, card.id),
            0,
            timing::Step::Lint,
        );
        let card_owned = card.clone();
        let resources = lint_resources(repo, &self.shared.deps.leases.names());
        let presets = self.shared.presets_for(identity);
        let place = super::session::settings_place(
            &self.shared.options.repo,
            repo,
            presets,
            identity.default_preset.as_deref(),
            &config.budget,
        );
        let lint_presets = presets.clone();
        let lint_default = identity.default_preset.clone();
        let lint_budget = config.budget.clone();
        let repo_name = self.shared.options.repo.clone();
        let repo_owned = repo.clone();
        let on_board = on_board.clone();
        let lint = blocking(move || {
            let place = super::session::settings_place(
                &repo_name,
                &repo_owned,
                &lint_presets,
                lint_default.as_deref(),
                &lint_budget,
            );
            claim::static_lint(&card_owned, place, &on_board, &resources)
        })
        .await;
        let checked = super::provider::card_lint(
            card,
            &lint,
            super::provider::Place {
                settings: place,
                has_codex_home: identity.codex_home.is_some(),
            },
            &self.shared.options.runners,
        );
        let linted = Linted {
            body: card.body.clone(),
            labels: card.labels.clone(),
            config: config.clone(),
            claimable: checked.claimable,
            findings: checked
                .findings
                .iter()
                .map(|f| format!("{}: {}", f.severity, f.message))
                .collect(),
            provider: checked.settings.as_ref().map_or_else(
                || super::DEFAULT_PROVIDER.to_owned(),
                |settings| settings.provider.value.clone(),
            ),
            candidates: checked
                .settings
                .map_or_else(Vec::new, |settings| settings.candidates),
            blockers: lint
                .contract
                .as_ref()
                .map_or_else(|| card.blocked_by.clone(), |c| card.blockers(c)),
            needs: lint
                .contract
                .as_ref()
                .map_or_else(Vec::new, |c| c.needs.clone()),
        };
        self.lints.insert(card.id.0, linted.clone());
        linted
    }

    /// Before a claim: the checkout is clean, and the identity checks pass (#2, rule 2). A
    /// refusal holds the repository, not the card.
    pub(super) async fn ready_to_claim(
        &mut self,
        repo: &Repo,
        identity: &Identity,
    ) -> Result<(), String> {
        if self.shared.options.agent.is_none() {
            return Err("the agent CLI `claude` was not found on PATH".to_owned());
        }
        // Worktree mode: the item runs off the daemon's clone, and the user may be working in
        // the checkout (E21); only stage 1 needs it clean.
        if repo.worktree.is_none() {
            let path = repo.path.clone();
            let dirty = blocking(move || bosun_git::clean_tree(&bosun_git::Git::new(path))).await;
            match dirty {
                Ok(reasons) if reasons.is_empty() => {}
                Ok(_) => {
                    return Err(
                        "the checkout has uncommitted changes; no item is claimed".to_owned()
                    );
                }
                Err(e) => return Err(format!("the checkout cannot be read: {e}")),
            }
        }
        if let Some((at, result)) = &self.checked
            && at.elapsed() < self.shared.options.recheck
        {
            return result.clone();
        }
        let shared = self.shared.clone();
        let repo = repo.clone();
        let name = repo.identity.clone();
        let identity = identity.clone();
        let result = blocking(move || {
            let bundle = identity::bundle(&name, &identity, &repo.path)?;
            identity::check(&bundle, &repo.path, shared.deps.logins.as_ref())
        })
        .await;
        self.checked = Some((Instant::now(), result.clone()));
        result
    }
}
