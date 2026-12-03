//! Heat's proposals in the daemon (#11, part D): `heat.evaluate` runs the detectors over a
//! repository's window and writes the reconciliation's batch (the landings the repository's done
//! items made first, [`bosun_heat::link`]), `heat.list` reads the proposals, `heat.dismiss`
//! dismisses one and `heat.land` records by hand that one's remedy landed (both with the
//! operator token). An evaluation also measures each landed proposal whose follow-up is due
//! ([`bosun_heat::measure`]); `heat.list` shows the before, the after and the outcome, and the
//! standing of each detector: its follow-ups and what the planner did with its proposals
//! ([`bosun_heat::standings`]).
//!
//! Before each repository's evaluation, its tracked files are listed once, read-only, at `HEAD`
//! of its configured root ([`bosun_git::tracked::all`]): its documents (U1) are derived from that
//! listing, and the new sightings of a file or a directory are named by it (#249,
//! [`bosun_heat::name_subjects`]). A listing that fails (no git repository, no `HEAD`, no git)
//! is logged and leaves U1 `insufficient`, and the evaluation goes on.
//!
//! `heat.list` lists the proposals (rows seen by two evaluations), and with `sightings` the open
//! sightings too, as state `sighting`; it counts the open sightings either way (`waiting`) and
//! gives each repository's stored last evaluation. A file or directory subject is shown by the
//! `subject_path` its sighting stored, else by its key with `/`.
//!
//! Each identity has its own [`Heat`] handle over its own store and repositories, so an
//! evaluation asked for one identity reads and writes that identity's rows only. One evaluation
//! runs at a time per identity: two calls never interleave their reads and writes. The user's
//! writes (`heat.dismiss`, `heat.land`) hold the same mutex around their read and write, so an
//! evaluation's batch never carries a step for a proposal the user moved after it read them.
//!
//! Besides `heat.evaluate`, a timer per identity ([`Heat::spawn`]) evaluates its repositories
//! through the same handle and mutex, and publishes after each evaluation that succeeded (see
//! below); `heat.evaluate` never publishes, so it writes only heat's own rows and needs no
//! operator token. What is due is decided from what is stored, per
//! repository ([`due`] over its [`HeatEvaluationRow`] and its newest finished session of the
//! loop, [`bosun_heat::newest_session`]), so a restart of the daemon neither delays nor repeats
//! an evaluation: a repository is evaluated [`SETTLE_MS`] after a session of it finished (at
//! the next [`TICK`]), and at least every [`DAY_MS`] for the follow-ups and the expiries; a
//! failed evaluation is stored with its error and retried [`RETRY_MS`] later. Whether an
//! evaluation counts what it finds again is the fresh rule of [`bosun_heat::reconcile_fresh`],
//! so `heat.evaluate` always evaluates and asking twice changes nothing.
//!
//! # Publishing (#252)
//!
//! A repository with `repo.<name>.publish_proposals = true` gets each of its proposals (a
//! finding seen by two evaluations; never a sighting) as one draft card in Backlog on its own
//! board ([`Heat::publish`], the text of [`crate::heat_card`]). Never Ready: a proposal is a
//! hypothesis with numbers, not a specified card; the planner specifies it (scope, acceptance,
//! mutants, verdict) and keeps its `Proposal: <key>` line, which links the landing. The body has
//! no `bosun` block, so even moved to Ready it fails lint (and a draft fails lint there anyway).
//!
//! - **Opt-in, default off.** The text is derived from transcripts and lands on a board others
//!   may read (an organisation's project of a work identity), the detectors' noise is not
//!   measured yet, and `bosun heat --format md` gives the planner every proposal already.
//! - **Only from the timer.** The pass runs in [`Heat::tick`] right after a repository's
//!   evaluation succeeded, so as often as evaluations do (a finished session, or once a day),
//!   and a failure (a public project, a lost scope) is retried at the next evaluation, not
//!   every tick. Never while the kill switch is thrown
//!   ([`Control::board_writes_stopped`]).
//! - **The proposal row is its own outbox.** An `open` proposal with `seen_count >= 2` is the
//!   pending write and `published` its acknowledgement; `create_draft` is idempotent per key,
//!   so a crash between the draft and the step re-sends the same key and finds the same card.
//!   The store refuses to publish a sighting, or a published proposal again.
//! - **At most [`PUBLISH_PER_DAY`] drafts per repository in any [`DAY_MS`]**, counted from the
//!   stored `published_ms`, so a restart does not reset it: the planner specifies each by hand,
//!   and more a day is a backlog nobody reads. `MAX_ACTIVE` bounds the total.
//! - **Identity isolation (#2).** Each identity's [`Heat`] holds its own store, its own
//!   repositories and only their boards, so a proposal is read from one identity's store and
//!   written to the board of the repository it was found in, under that identity's `gh`.
//! - The pass holds the identity's mutex between its read and its step, so a `heat.dismiss`
//!   cannot interleave and leave a draft for a proposal it dismissed meanwhile.
//!
//! Out of scope: a dismissed or expired proposal leaves its draft on the board (removing the
//! user's cards is the user's), and the planner is not told through the notify outbox that a
//! draft was published.
//!
//! # Follow-up comments (#275)
//!
//! A measured proposal (`reached`, `moved`, `not_moved` or `insufficient`) of a repository with
//! `publish_proposals` gets one comment, keyed `followup:<key>`, with its metric, before, after,
//! target, window, outcome and guard ([`Heat::post_followups`], the text of
//! [`crate::heat_card::followup`], redacted whole, with no `Proposal:` line and no `bosun`
//! block).
//!
//! - **Where.** On the landed item's issue (its card on the repository's board) when the row
//!   names an item; else on the proposal's own card when it has a number (a local-file draft);
//!   else nowhere: a Projects v2 draft has no issue and takes no comments, so the follow-up of
//!   one landed by hand stays in `bosun heat` ([`crate::heat_card::followup_target`]).
//! - **Only from the timer**, in [`Heat::tick`] right after the publish pass, with the same kill
//!   switch, and like it gated by `publish_proposals` (the text is derived from transcripts) and
//!   by the repository having a board. Its error is logged and retried at the next evaluation.
//! - **Retried with the next due evaluation**, not at every [`TICK`]: a follow-up reports a
//!   measurement days after the landing, so a delay of up to [`DAY_MS`] costs nothing, while a
//!   retry at every tick would call the board every minute, for ever, for a target that is gone.
//! - **Once.** The row is its own outbox again: `measured` with no `followup_posted_ms` is the
//!   pending comment and [`Write::ProposalFollowupPosted`] its acknowledgement, which the store
//!   refuses twice; the comment is keyed, and the lookup by key runs before every create, so a
//!   crash between the comment and the acknowledgement finds the same comment. Oldest
//!   `measured_ms` first. A row whose comment fails (its issue is gone) is logged once per text
//!   and skipped, so it does not hold the newer ones; a store error ends the pass and the rest
//!   wait for the next.
//! - **Identity isolation (#2).** The pass reads only the rows of its own repository, holds the
//!   identity's mutex, and writes to that repository's board under the identity's `gh`.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    DetectorStanding, HeatDismissParams, HeatEvaluateParams, HeatEvaluation, HeatInsufficient,
    HeatLandParams, HeatLastEvaluation, HeatListParams, HeatProposals, HeatRepoEvaluation, Method,
    ProposalView, method,
};
use bosun_config::Repo;
use bosun_core::proposal::{LandedHow, ProposalState, SubjectKind, is_active};
use bosun_heat::SETTLE_MS;
use bosun_store::{HeatEvaluationRow, ProposalRow, ProposalStep, Reader, Write, Writer};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::api::{call, failed};
use crate::control::Control;
use crate::executor::board::Shared;
use crate::executor::said::Said;
use crate::overview::now_ms;
use crate::repo_set::{RepoSet, Snapshot};
use crate::state::{Served, State};

/// The longest time between two evaluations of a repository: the follow-ups and the expiries
/// need the clock even in a quiet repository.
pub(crate) const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// The wait after a failed evaluation before the next try: a deterministic failure is not
/// retried and logged at every tick.
pub(crate) const RETRY_MS: i64 = 60 * 60 * 1000;
/// The most drafts the publish pass writes per repository in any [`DAY_MS`].
pub(crate) const PUBLISH_PER_DAY: usize = 3;
/// How often the timer asks [`due`].
const TICK: Duration = Duration::from_secs(60);

/// Whether the timer evaluates a repository at `now_ms`, from its stored last evaluation `last`
/// and `newest_run_ms`, the end of its newest finished session of the loop. Never when the clock
/// went back behind the last try; after a failure not before [`RETRY_MS`]; otherwise due with no
/// evaluation yet, [`SETTLE_MS`] after a session newer than the watermark finished, or
/// [`DAY_MS`] after the last evaluation.
pub(crate) fn due(
    last: Option<&HeatEvaluationRow>,
    newest_run_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    // Mutant (`mutant_heat_timer_at_start`): the stored row is ignored, so every start (and
    // every tick) evaluates.
    let last = if bosun_mutant::mutant!("mutant_heat_timer_at_start") {
        None
    } else {
        last
    };
    let Some(last) = last else {
        return true;
    };
    if now_ms < last.tried_ms {
        return false;
    }
    // Mutant (`mutant_heat_failed_evaluation_retries_every_tick`): the error is ignored.
    if last.error.is_some()
        && !bosun_mutant::mutant!("mutant_heat_failed_evaluation_retries_every_tick")
        && now_ms - last.tried_ms < RETRY_MS
    {
        return false;
    }
    let Some(at_ms) = last.at_ms else {
        return true;
    };
    // Mutant (`mutant_heat_finished_session_not_due`): a newer finished session does not make
    // an evaluation due.
    let session = !bosun_mutant::mutant!("mutant_heat_finished_session_not_due")
        && newest_run_ms
            .is_some_and(|ended| Some(ended) > last.run_ms && now_ms - ended >= SETTLE_MS);
    session || now_ms - at_ms >= DAY_MS
}

/// The write that stores the outcome of a repository's evaluation at `now_ms` when it failed
/// (its evaluation or the write of its batch): its error, with the last evaluation and the
/// watermark kept. A success is stored by the batch's own [`Write::HeatEvaluated`].
pub(crate) fn failure<T>(key: &str, now_ms: i64, outcome: &Result<T, String>) -> Option<Write> {
    outcome
        .as_ref()
        .err()
        .map(|error| Write::HeatEvaluationFailed {
            repo: key.to_owned(),
            at_ms: now_ms,
            error: error.clone(),
        })
}

/// The evaluations of one identity: its reader, its writer (the daemon is the store's single
/// writer) and its repositories, by name. Clones share one mutex.
#[derive(Clone)]
pub(crate) struct Heat {
    reader: Reader,
    writer: Writer,
    /// The repositories the identity serves now, read at each use (#10); the board of each
    /// that has one is where its proposals are published, and nowhere else.
    repos: RepoSet,
    /// The daemon's control, for the kill switch: attached once the daemon has it. Until then
    /// the timer publishes nothing.
    control: Arc<OnceLock<Control>>,
    /// Held for the whole of an evaluation, the timer's and `heat.evaluate`'s alike, and around
    /// the read and write of `heat.dismiss` and `heat.land`, and of each publish pass.
    running: Arc<tokio::sync::Mutex<()>>,
    /// The last failure said of each proposal's follow-up, by proposal key: a target that keeps
    /// failing is logged once per text, not at every evaluation.
    followup_said: Arc<std::sync::Mutex<BTreeMap<String, Said>>>,
}

impl std::fmt::Debug for Heat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Heat")
            .field("repos", &self.repos)
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl Heat {
    /// The evaluations of the identity whose store is `store` and whose repositories, with
    /// their boards, are `repos`.
    pub(crate) fn of(store: &bosun_store::Store, repos: RepoSet) -> Self {
        // Mutant (`mutant_repos_copied_at_start`): heat keeps the repositories as they are now.
        let repos = if bosun_mutant::mutant!("mutant_repos_copied_at_start") {
            let now = repos.snapshot();
            RepoSet::new(now.list.clone(), now.boards.clone())
        } else {
            repos
        };
        Self {
            reader: store.reader().clone(),
            writer: store.writer().clone(),
            repos,
            control: Arc::default(),
            running: Arc::new(tokio::sync::Mutex::new(())),
            followup_said: Arc::default(),
        }
    }

    /// The board of the repository `repo` in `repos`, if it has one this version reads.
    fn board(repos: &Snapshot, repo: &str) -> Option<Shared> {
        Some(repos.boards.get(repo)?.as_ref().ok()?.queue.clone())
    }

    /// Whether the failure `text` of the follow-up of proposal `key` is to be logged: its first
    /// failure, or one whose text changed ([`Said::first`]).
    pub(crate) fn followup_failed(&self, key: &str, text: &str) -> bool {
        // Mutant (`mutant_heat_followup_failure_said_every_pass`): every failure is said.
        if bosun_mutant::mutant!("mutant_heat_followup_failure_said_every_pass") {
            return true;
        }
        self.followup_said
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default()
            .first(text)
    }

    /// The follow-up of proposal `key` is posted: its next failure is said again.
    pub(crate) fn followup_posted(&self, key: &str) {
        self.followup_said
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }

    /// Gives the timer the daemon's control: from now on its publish passes run, held while
    /// the kill switch is thrown.
    pub(crate) fn attach(&self, control: Control) {
        let _ = self.control.set(control);
    }

    /// The identity's mutex of evaluations and of the user's writes, held until the guard drops.
    pub(crate) async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.running.lock().await
    }

    /// The mutex's guard if it is free now. The mutex is fair: a released guard goes to the
    /// first waiter, so this is `None` right after a release while a call waits for it.
    #[cfg(test)]
    pub(crate) fn try_lock(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.running.try_lock().ok()
    }

    /// The timer of the identity `identity`: every [`TICK`] one [`Heat::tick`] with the real
    /// clock, until the task is aborted.
    pub(crate) fn spawn(&self, identity: String) -> JoinHandle<()> {
        let heat = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                heat.tick(&identity, now_ms()).await;
            }
        })
    }

    /// One tick of the timer at `now_ms`: for each repository, its stored last evaluation and
    /// its newest finished session; each one [`due`] is evaluated through [`Heat::evaluate`]
    /// (which stores and logs a failure). A repository whose state cannot be read is logged and
    /// skipped. The evaluations, by repository path key.
    pub(crate) async fn tick(
        &self,
        identity: &str,
        now_ms: i64,
    ) -> Vec<(String, HeatRepoEvaluation)> {
        let mut out = Vec::new();
        let repos = self.repos.snapshot();
        for (name, config) in &repos.list {
            let key = config.key.as_str();
            let state = async {
                let last = self.reader.heat_evaluation(key).await?;
                let newest = bosun_heat::newest_session(&self.reader, key, now_ms).await?;
                Ok::<_, bosun_store::Error>((last, newest))
            };
            let (last, newest) = match state.await {
                Ok(state) => state,
                Err(e) => {
                    crate::log::log!(
                        "bosund: identity {identity}: heat of {name}: the last evaluation is \
                         not read: {e}"
                    );
                    continue;
                }
            };
            if !due(last.as_ref(), newest, now_ms) {
                continue;
            }
            match self.evaluate(identity, Some(name), now_ms).await {
                Ok(evaluated) => {
                    let succeeded = evaluated.iter().any(|(_, s)| s.error.is_none());
                    out.extend(evaluated);
                    // Mutant (`mutant_heat_tick_never_publishes`): the timer only evaluates.
                    if succeeded && !bosun_mutant::mutant!("mutant_heat_tick_never_publishes") {
                        // Not attached yet: held, as with the kill switch thrown.
                        let stopped = self.control.get().is_none_or(Control::board_writes_stopped);
                        if let Err(e) = self.publish(name, now_ms, stopped).await {
                            crate::log::log!(
                                "bosund: identity {identity}: heat of {name}: publishing: {e}"
                            );
                        }
                        if let Err(e) = self.post_followups(name, now_ms, stopped).await {
                            crate::log::log!(
                                "bosund: identity {identity}: heat of {name}: follow-ups: {e}"
                            );
                        }
                    }
                }
                Err(e) => crate::log::log!("bosund: identity {identity}: heat: {e}"),
            }
        }
        out
    }

    /// Publishes the proposals of the repository named `repo` at `now_ms` as draft cards on
    /// its board, under the identity's mutex: nothing while `stopped` (the kill switch), for a
    /// repository without `publish_proposals` or without a board. The open proposals (seen at
    /// least twice), highest impact first (none last), then oldest, then by key, up to what is
    /// left of [`PUBLISH_PER_DAY`] in the last [`DAY_MS`]: each one's draft, then its
    /// `Published` step. The drafts published.
    ///
    /// # Errors
    ///
    /// `repo` names no repository of the identity, or the board's or the store's first error,
    /// which ends the pass: the rows left stay `open` for the next one.
    pub(crate) async fn publish(
        &self,
        repo: &str,
        now_ms: i64,
        stopped: bool,
    ) -> Result<u64, String> {
        // Mutant (`mutant_heat_publish_during_kill_switch`): the kill switch is ignored.
        if stopped && !bosun_mutant::mutant!("mutant_heat_publish_during_kill_switch") {
            return Ok(0);
        }
        let repos = self.repos.snapshot();
        let (_, config) = repos
            .list
            .iter()
            .find(|(n, _)| n == repo)
            .ok_or_else(|| format!("no repository named {repo:?}"))?;
        // Mutant (`mutant_heat_publish_ignores_opt_in`): every repository publishes.
        if !config.publish_proposals && !bosun_mutant::mutant!("mutant_heat_publish_ignores_opt_in")
        {
            return Ok(0);
        }
        let Some(board) = Self::board(&repos, repo) else {
            return Ok(0);
        };
        let _running = self.lock().await;
        // Mutant (`mutant_heat_publish_any_repo`): every repository's proposals are read.
        let asked = if bosun_mutant::mutant!("mutant_heat_publish_any_repo") {
            None
        } else {
            Some(config.key.as_str())
        };
        let rows = self
            .reader
            .proposals(asked)
            .await
            .map_err(|e| e.to_string())?;
        let recent = rows
            .iter()
            .filter(|row| row.published_ms.is_some_and(|at| at >= now_ms - DAY_MS))
            .count();
        // Mutant (`mutant_heat_publish_no_rate_limit`): no daily limit.
        let left = if bosun_mutant::mutant!("mutant_heat_publish_no_rate_limit") {
            usize::MAX
        } else {
            PUBLISH_PER_DAY.saturating_sub(recent)
        };
        let mut candidates: Vec<&ProposalRow> = rows
            .iter()
            .filter(|row| {
                // Mutant (`mutant_heat_publish_published_again`): a published row is taken too.
                let state = row.state == ProposalState::Open
                    || (bosun_mutant::mutant!("mutant_heat_publish_published_again")
                        && row.state == ProposalState::Published);
                // Mutant (`mutant_heat_publish_sighting`): a sighting is taken too.
                state
                    && (row.seen_count >= 2
                        || bosun_mutant::mutant!("mutant_heat_publish_sighting"))
            })
            .collect();
        candidates.sort_by(|a, b| {
            let impact = |row: &ProposalRow| std::cmp::Reverse(row.impact_eqv_estimate);
            impact(a)
                .cmp(&impact(b))
                .then(a.created_ms.cmp(&b.created_ms))
                .then_with(|| a.key.cmp(&b.key))
        });
        let mut published = 0;
        for row in candidates.into_iter().take(left) {
            let (key, title, body) = crate::heat_card::draft(row, &subject(row));
            let queue = board.clone();
            let draft =
                tokio::task::spawn_blocking(move || queue.create_draft(&key, &title, &body))
                    .await
                    .map_err(|e| format!("the draft of proposal {} stopped: {e}", row.key))?
                    .map_err(|e| format!("the draft of proposal {}: {e}", row.key))?;
            self.writer
                .write(vec![Write::ProposalStep {
                    key: row.key.clone(),
                    step: ProposalStep::Published {
                        card_key: draft.card_key.clone(),
                        issue_number: draft.item.map(|i| i.0),
                    },
                    at_ms: now_ms,
                }])
                .await
                .map_err(|e| e.to_string())?;
            crate::log::log!(
                "bosund: heat: published proposal {} as {} on {repo}",
                row.key,
                draft.card_key
            );
            published += 1;
        }
        Ok(published)
    }

    /// Posts the follow-up comment of each measured proposal of the repository named `repo` at
    /// `now_ms` on its board, under the identity's mutex: nothing while `stopped` (the kill
    /// switch), for a repository without `publish_proposals` (the text is derived from
    /// transcripts, as a draft's) or without a board. The measured proposals not posted yet that
    /// have a [`crate::heat_card::followup_target`], oldest `measured_ms` first: each one's
    /// keyed comment, then its [`Write::ProposalFollowupPosted`]. The comments posted.
    ///
    /// A row whose comment fails (its issue was deleted, the board is unreachable) is logged,
    /// once per text ([`Heat::followup_failed`]), and skipped: it stays unposted and the newer
    /// rows are still posted. It is retried at the next pass, which comes with the next due
    /// evaluation ([`Heat::tick`]), not at every tick: a follow-up reports a measurement days
    /// after the landing, so a delay of up to [`DAY_MS`] costs nothing, while a retry at every
    /// tick would call the board every minute, for ever, for a target that is gone.
    ///
    /// # Errors
    ///
    /// `repo` names no repository of the identity, or the store's first error, which ends the
    /// pass: the rows left wait for the next one. A board failure of one row does not end it.
    pub(crate) async fn post_followups(
        &self,
        repo: &str,
        now_ms: i64,
        stopped: bool,
    ) -> Result<u64, String> {
        if stopped {
            return Ok(0);
        }
        let repos = self.repos.snapshot();
        let (_, config) = repos
            .list
            .iter()
            .find(|(n, _)| n == repo)
            .ok_or_else(|| format!("no repository named {repo:?}"))?;
        if !config.publish_proposals {
            return Ok(0);
        }
        let Some(board) = Self::board(&repos, repo) else {
            return Ok(0);
        };
        let _running = self.lock().await;
        // Mutant (`mutant_heat_followup_any_repo`): every repository's proposals are read.
        let asked = if bosun_mutant::mutant!("mutant_heat_followup_any_repo") {
            None
        } else {
            Some(config.key.as_str())
        };
        let rows = self
            .reader
            .proposals(asked)
            .await
            .map_err(|e| e.to_string())?;
        let mut due: Vec<(&ProposalRow, bosun_queue::ItemId)> = rows
            .iter()
            .filter(|row| row.state == ProposalState::Measured)
            // Mutant (`mutant_heat_followup_posted_twice`): a posted row is taken too.
            .filter(|row| {
                row.followup_posted_ms.is_none()
                    || bosun_mutant::mutant!("mutant_heat_followup_posted_twice")
            })
            .filter_map(|row| Some((row, crate::heat_card::followup_target(row)?)))
            .collect();
        due.sort_by(|(a, _), (b, _)| {
            a.measured_ms
                .cmp(&b.measured_ms)
                .then_with(|| a.key.cmp(&b.key))
        });
        let mut posted = 0;
        for (row, target) in due {
            let (key, body) = crate::heat_card::followup(row, &subject(row));
            let queue = board.clone();
            let sent = match tokio::task::spawn_blocking(move || {
                queue.upsert_comment(target, &key, &body)
            })
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(format!("it stopped: {e}")),
            };
            if let Err(e) = sent {
                // Mutant (`mutant_heat_followup_failure_ends_pass`): the first board failure
                // ends the pass, as before #284, so a target that is gone holds the newer ones.
                if bosun_mutant::mutant!("mutant_heat_followup_failure_ends_pass") {
                    return Err(format!("the follow-up of proposal {}: {e}", row.key));
                }
                if self.followup_failed(&row.key, &e) {
                    crate::log::log!(
                        "bosund: heat: the follow-up of proposal {} on {repo}#{} is not posted: \
                         {e}; it is retried at the next evaluation",
                        row.key,
                        target.0
                    );
                }
                continue;
            }
            self.writer
                .write(vec![Write::ProposalFollowupPosted {
                    key: row.key.clone(),
                    at_ms: now_ms,
                }])
                .await
                .map_err(|e| e.to_string())?;
            self.followup_posted(&row.key);
            crate::log::log!(
                "bosund: heat: posted the follow-up of proposal {} on {repo}#{}",
                row.key,
                target.0
            );
            posted += 1;
        }
        Ok(posted)
    }

    /// Evaluates the repository named `repo`, or each one, at `now_ms`, and writes each
    /// repository's batch in one transaction, with the time its read and detection took. A
    /// repository whose evaluation or write fails is logged, stored with its error
    /// ([`failure`]) and reported with it; the others go on.
    ///
    /// # Errors
    ///
    /// `repo` names no repository of the identity.
    pub(crate) async fn evaluate(
        &self,
        identity: &str,
        repo: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<(String, HeatRepoEvaluation)>, String> {
        let served = self.repos.snapshot();
        let repos: Vec<&(String, Repo)> = match repo {
            None => served.list.iter().collect(),
            Some(name) => {
                vec![served.list.iter().find(|(n, _)| n == name).ok_or_else(|| {
                    format!("identity {identity} has no repository named {name:?}")
                })?]
            }
        };
        let _running = self.lock().await;
        let mut out = Vec::new();
        for (name, config) in repos {
            let key = config.key.as_str();
            let listing = match listing(config).await {
                Ok(listing) => Ok(Some(listing)),
                Err(e) => {
                    crate::log::log!(
                        "bosund: identity {identity}: heat of {name}: the documents are not \
                         listed, U1 is insufficient: {e}"
                    );
                    // Mutant (`mutant_heat_listing_failure_fails_evaluation`): a failed listing
                    // is the repository's error.
                    if bosun_mutant::mutant!("mutant_heat_listing_failure_fails_evaluation") {
                        Err(e)
                    } else {
                        Ok(None)
                    }
                }
            };
            let outcome = match listing {
                Err(e) => Err(e),
                Ok(listing) => self.evaluate_one(key, listing, now_ms).await,
            };
            if let Some(write) = failure(key, now_ms, &outcome)
                && let Err(e) = self.writer.write(vec![write]).await
            {
                crate::log::log!(
                    "bosund: identity {identity}: heat of {name}: the failure is not stored: {e}"
                );
            }
            let summary = match outcome {
                Ok(evaluation) => summary(key, &evaluation),
                Err(e) => {
                    crate::log::log!("bosund: identity {identity}: heat of {name}: {e}");
                    HeatRepoEvaluation {
                        error: Some(e),
                        ..summary(key, &bosun_heat::Evaluation::default())
                    }
                }
            };
            out.push((key.to_owned(), summary));
        }
        Ok(out)
    }

    /// Evaluates the repository at path key `key` and writes its batch, its
    /// [`Write::HeatEvaluated`] with the time the read and detection took. `listing` is its
    /// [`Listing`], `None` when it failed.
    async fn evaluate_one(
        &self,
        key: &str,
        listing: Option<Listing>,
        now_ms: i64,
    ) -> Result<bosun_heat::Evaluation, String> {
        let started = Instant::now();
        let (documents, tracked) = match listing {
            Some(Listing { all, documents }) => (Some(documents), Some(all)),
            None => (None, None),
        };
        let mut evaluation =
            bosun_heat::evaluate(&self.reader, key, documents, tracked.as_deref(), now_ms)
                .await
                .map_err(|e| e.to_string())?;
        let took = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        for write in &mut evaluation.writes {
            if let Write::HeatEvaluated { took_ms, .. } = write {
                *took_ms = Some(took);
            }
        }
        self.writer
            .write(evaluation.writes.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(evaluation)
    }
}

/// A repository's tracked files at `HEAD`, listed once.
struct Listing {
    /// Every tracked file, repository-relative, `/`, git's case.
    all: Vec<String>,
    /// Those that are documents by the globs of the default thresholds.
    documents: Vec<String>,
}

/// The tracked files of `repo` at `HEAD` of its configured root and its documents among them,
/// listed read-only on a blocking thread.
///
/// # Errors
///
/// The root is no git repository, has no `HEAD`, or git does not run.
async fn listing(repo: &Repo) -> Result<Listing, String> {
    let path = repo.path.clone();
    tokio::task::spawn_blocking(move || {
        let thresholds = bosun_heat::Thresholds::default();
        let suffixes = thresholds.document_suffixes()?;
        let all = bosun_git::tracked::all(&bosun_git::Git::new(path), "HEAD")
            .map_err(|e| e.to_string())?;
        let documents = bosun_git::tracked::with_suffix(&all, &suffixes);
        Ok(Listing { all, documents })
    })
    .await
    .map_err(|e| format!("the listing of the documents stopped: {e}"))?
}

fn summary(key: &str, evaluation: &bosun_heat::Evaluation) -> HeatRepoEvaluation {
    let s = evaluation.summary;
    HeatRepoEvaluation {
        repo: bosun_api::RepoRef {
            name: None,
            path: key.to_owned(),
        },
        findings: s.findings,
        sightings: s.sightings,
        promoted: s.promoted,
        held_back: s.held_back,
        waiting: s.waiting,
        fresh: evaluation.fresh,
        seen: s.seen,
        forgotten: s.forgotten,
        expired: s.expired,
        cooled_down: s.cooled_down,
        skipped: s.skipped,
        landed: s.landed,
        measured: s.measured,
        insufficient: evaluation
            .insufficient
            .iter()
            .map(|i| HeatInsufficient {
                detector: i.detector.to_owned(),
                provider: i.provider.clone(),
                closed_items: i.closed_items,
                run_sessions: i.run_sessions,
                reason: i.reason.map(str::to_owned),
            })
            .collect(),
        error: None,
    }
}

/// `heat.metrics`, `heat.evaluate`, `heat.list`, `heat.dismiss` and `heat.land`.
pub(crate) async fn dispatch(state: &State, name: &str, p: Value) -> Result<Value, ErrorObject> {
    match name {
        method::HeatMetrics::NAME => crate::api::heat_metrics(state, p).await,
        method::HeatEvaluate::NAME => {
            call::<method::HeatEvaluate, _, _>(p, |p| async move { evaluate(state, &p).await })
                .await
        }
        method::HeatList::NAME => {
            call::<method::HeatList, _, _>(p, |p| async move {
                list(state.identity(&p.identity)?, &p, now_ms()).await
            })
            .await
        }
        method::HeatDismiss::NAME => {
            call::<method::HeatDismiss, _, _>(p, |p| async move {
                // Mutant (`mutant_heat_dismiss_without_token`): any caller may dismiss.
                if !bosun_mutant::mutant!("mutant_heat_dismiss_without_token") {
                    state.control.authorize(&p.operator)?;
                }
                dismiss(state.identity(&p.identity)?, &p).await
            })
            .await
        }
        method::HeatLand::NAME => {
            call::<method::HeatLand, _, _>(p, |p| async move {
                state.control.authorize(&p.operator)?;
                land(state.identity(&p.identity)?, &p).await
            })
            .await
        }
        _ => Err(ErrorObject::new(
            code::METHOD_NOT_FOUND,
            format!("no method {name}"),
        )),
    }
}

/// Evaluates now, with the real clock, the identity's repository `p.repo` or each of them. It
/// writes only heat's own rows, so it takes no operator token: it never publishes a draft
/// (only the timer does, [`Heat::tick`]).
async fn evaluate(state: &State, p: &HeatEvaluateParams) -> Result<HeatEvaluation, ErrorObject> {
    let served = state.identity(&p.identity)?;
    let now = now_ms();
    // Mutant (`mutant_heat_evaluate_other_identity`): every other identity of the daemon is
    // evaluated too, each into its own store.
    if bosun_mutant::mutant!("mutant_heat_evaluate_other_identity") {
        for other in state.identities.values() {
            if other.name != served.name {
                let _ = other.heat.evaluate(&other.name, None, now).await;
            }
        }
    }
    let repos = served
        .heat
        .evaluate(&served.name, p.repo.as_deref(), now)
        .await
        .map_err(|e| ErrorObject::new(code::INVALID_PARAMS, e))?
        .into_iter()
        .map(|(key, summary)| HeatRepoEvaluation {
            repo: served.repo(&key),
            ..summary
        })
        .collect();
    Ok(HeatEvaluation {
        identity: served.name.clone(),
        at_ms: now,
        repos,
    })
}

/// Whether `row` is a sighting: open and seen by one evaluation only, no proposal yet.
fn is_sighting(row: &ProposalRow) -> bool {
    row.state == ProposalState::Open && row.seen_count < 2
}

/// The identity's proposals: rows seen in two evaluations at least, active unless `p.all`, and
/// the open sightings with `p.sightings`; the count of the open sightings either way, and the
/// last evaluation of each repository asked; the detectors' standings at `now_ms`. Reads only.
async fn list(
    served: &Served,
    p: &HeatListParams,
    now_ms: i64,
) -> Result<HeatProposals, ErrorObject> {
    let repos = served.repos.snapshot();
    let asked: Vec<&(String, Repo)> = match &p.repo {
        None => repos.list.iter().collect(),
        Some(name) => vec![repos.list.iter().find(|(n, _)| n == name).ok_or_else(|| {
            ErrorObject::new(
                code::INVALID_PARAMS,
                format!("identity {} has no repository named {name:?}", served.name),
            )
        })?],
    };
    let repo = p.repo.as_ref().map(|_| asked[0].1.key.as_str());
    let reader = served.store.reader();
    let every = reader.proposals(None).await.map_err(failed)?;
    let detectors = bosun_heat::standings(&every, now_ms)
        .into_iter()
        .map(|s| DetectorStanding {
            detector: s.detector,
            measured: s.measured,
            improved: s.improved,
            dismissed: s.dismissed,
            accepted: s.accepted,
            ignored: s.ignored,
            pending: s.pending,
            acceptance_pct: s.acceptance_pct,
            flagged: s.flagged.map(str::to_owned),
        })
        .collect();
    let rows = match repo {
        None => every,
        Some(_) => reader.proposals(repo).await.map_err(failed)?,
    };
    let waiting = rows.iter().filter(|row| is_sighting(row)).count() as u64;
    // Mutant (`mutant_heat_list_sightings_unasked`): the sightings are listed unasked.
    let sightings = p.sightings || bosun_mutant::mutant!("mutant_heat_list_sightings_unasked");
    let proposals = rows
        .into_iter()
        .filter(|row| {
            if is_sighting(row) {
                sightings
            } else {
                row.seen_count >= 2 && (p.all || is_active(row.state))
            }
        })
        .map(|row| view(served, row))
        .collect();
    let mut evaluations = Vec::new();
    for (_, config) in asked {
        let last = reader.heat_evaluation(&config.key).await.map_err(failed)?;
        evaluations.push(HeatLastEvaluation {
            repo: served.repo(&config.key),
            at_ms: last.as_ref().and_then(|l| l.at_ms),
            tried_ms: last.as_ref().map(|l| l.tried_ms),
            took_ms: last.as_ref().and_then(|l| l.took_ms),
            error: last.and_then(|l| l.error),
        });
    }
    Ok(HeatProposals {
        identity: served.name.clone(),
        proposals,
        detectors,
        waiting,
        evaluations,
    })
}

/// Dismisses the identity's proposal `p.key` when it is open or published, under the identity's
/// mutex of evaluations. A key of no row of the identity's store and a sighting (seen once, not
/// a proposal yet) are refused alike.
async fn dismiss(served: &Served, p: &HeatDismissParams) -> Result<ProposalView, ErrorObject> {
    // Mutant (`mutant_heat_user_write_without_lock`): the dismissal does not wait for a running
    // evaluation.
    let _running = if bosun_mutant::mutant!("mutant_heat_user_write_without_lock") {
        None
    } else {
        Some(served.heat.lock().await)
    };
    let reader = served.store.reader();
    let row = reader
        .proposal(&p.key)
        .await
        .map_err(failed)?
        .filter(|row| row.seen_count >= 2)
        .ok_or_else(|| {
            ErrorObject::new(
                code::INVALID_PARAMS,
                format!("identity {} has no proposal {:?}", served.name, p.key),
            )
        })?;
    if !matches!(row.state, ProposalState::Open | ProposalState::Published) {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!(
                "proposal {} is {}: only an open or published proposal can be dismissed",
                row.key,
                row.state.as_str()
            ),
        ));
    }
    served
        .store
        .writer()
        .write(vec![Write::ProposalStep {
            key: row.key.clone(),
            step: ProposalStep::Dismissed {
                reason: p.reason.clone().unwrap_or_default(),
            },
            at_ms: now_ms(),
        }])
        .await
        .map_err(|e| ErrorObject::new(code::INVALID_PARAMS, e.to_string()))?;
    let row = reader
        .proposal(&row.key)
        .await
        .map_err(failed)?
        .ok_or_else(|| ErrorObject::new(code::INTERNAL_ERROR, "the dismissed proposal vanished"))?;
    Ok(view(served, row))
}

/// Whether `sha` is a commit id: 7 to 40 hex digits.
fn is_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Records that the remedy of the identity's proposal `p.key` landed now, by hand, when it is
/// open or published: its `Landed` step and its repository's annotation, in one batch, under the
/// identity's mutex of evaluations. A key of no row of the identity's store and a sighting are
/// refused alike.
async fn land(served: &Served, p: &HeatLandParams) -> Result<ProposalView, ErrorObject> {
    if let Some(sha) = p.sha.as_deref().filter(|sha| !is_sha(sha)) {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!("{sha:?} is not a commit id: 7 to 40 hex digits"),
        ));
    }
    // Mutant (`mutant_heat_land_without_lock`): the landing does not wait for a running
    // evaluation.
    let _running = if bosun_mutant::mutant!("mutant_heat_land_without_lock") {
        None
    } else {
        Some(served.heat.lock().await)
    };
    let reader = served.store.reader();
    let row = reader
        .proposal(&p.key)
        .await
        .map_err(failed)?
        .filter(|row| row.seen_count >= 2)
        .ok_or_else(|| {
            ErrorObject::new(
                code::INVALID_PARAMS,
                format!("identity {} has no proposal {:?}", served.name, p.key),
            )
        })?;
    if !matches!(row.state, ProposalState::Open | ProposalState::Published) {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!(
                "proposal {} is {}: only an open or published proposal can land",
                row.key,
                row.state.as_str()
            ),
        ));
    }
    let writes = bosun_heat::landed(
        &row,
        None,
        p.sha.as_deref().map(str::to_ascii_lowercase),
        LandedHow::Manual,
        now_ms(),
    );
    served
        .store
        .writer()
        .write(writes)
        .await
        .map_err(|e| ErrorObject::new(code::INVALID_PARAMS, e.to_string()))?;
    let row = reader
        .proposal(&row.key)
        .await
        .map_err(failed)?
        .ok_or_else(|| ErrorObject::new(code::INTERNAL_ERROR, "the landed proposal vanished"))?;
    Ok(view(served, row))
}

/// The confounder a follow-up recorded in `params`, as one line.
pub(crate) fn confounder(params: &Value) -> Option<String> {
    let c = params.get("confounder")?;
    let models = |name: &str| -> String {
        c.get(name)
            .and_then(Value::as_array)
            .map_or_else(String::new, |models| {
                models
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
    };
    Some(format!(
        "models before: {}; after: {}",
        models("models_before"),
        models("models_after")
    ))
}

/// The subject of `row` as shown ([`shown_subject`] over its stored parameters): what
/// `heat.list` shows and a published draft names.
pub(crate) fn subject(row: &ProposalRow) -> String {
    let params: Value = serde_json::from_str(&row.params_json).unwrap_or(Value::Null);
    shown_subject(row, &params)
}

/// The subject as shown: for a file or a directory the `subject_path` its sighting stored
/// (#249), else (a row older than it) its key with `/`; any other subject as stored. The key
/// itself stays the stored subject: the dedup and the follow-up read it.
pub(crate) fn shown_subject(row: &ProposalRow, params: &Value) -> String {
    if !matches!(row.subject_kind, SubjectKind::File | SubjectKind::Dir) {
        return row.subject.clone();
    }
    params
        .get("subject_path")
        .and_then(Value::as_str)
        .map_or_else(|| row.subject.replace('\\', "/"), str::to_owned)
}

fn view(served: &Served, row: ProposalRow) -> ProposalView {
    let evidence = serde_json::from_str(&row.evidence_json).unwrap_or_default();
    let params: Value = serde_json::from_str(&row.params_json).unwrap_or(Value::Null);
    let subject = shown_subject(&row, &params);
    let remedy = bosun_heat::proposal_remedy(&row).to_owned();
    let state = if is_sighting(&row) {
        "sighting"
    } else {
        row.state.as_str()
    };
    ProposalView {
        repo: served.repo(&row.repo),
        key: row.key,
        provider: row.provider,
        detector: row.detector,
        detector_version: row.detector_version,
        remedy,
        subject_kind: row.subject_kind.as_str().to_owned(),
        subject,
        metric: row.metric,
        unit: row.unit,
        estimate: row.estimate,
        baseline_value: row.baseline_value,
        threshold: row.threshold,
        target_value: row.target_value,
        window_from_ms: row.window_from_ms,
        window_to_ms: row.window_to_ms,
        sample: row.sample,
        impact_eqv_estimate: row.impact_eqv_estimate,
        state: state.to_owned(),
        created_ms: row.created_ms,
        last_seen_ms: row.last_seen_ms,
        seen_count: row.seen_count,
        dismiss_reason: row.dismiss_reason.filter(|r| !r.is_empty()),
        landed_how: row.landed_how.map(|how| how.as_str().to_owned()),
        landed_sha: row.landed_sha,
        landed_ms: row.landed_ms,
        followup_due_ms: row.followup_due_ms,
        item: row.item.map(|item| item.0),
        after_value: row.after_value,
        after_scaled: params.get("after_scaled").and_then(Value::as_i64),
        after_sample: row.after_sample,
        outcome: row.outcome.map(|o| o.as_str().to_owned()),
        measured_ms: row.measured_ms,
        guard_metric: row.guard_metric,
        guard_baseline: row.guard_baseline,
        guard_after: row.guard_after,
        drift: params.get("drift").and_then(Value::as_i64),
        confounder: confounder(&params),
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use bosun_store::{HeatEvaluationRow, Write};

    use super::{DAY_MS, RETRY_MS, SETTLE_MS, due, failure};

    const MINUTE: i64 = 60 * 1000;
    /// 2000-03-01T00:00:00Z.
    const T: i64 = 951_868_800_000;

    /// A stored successful evaluation at `at_ms` that saw the sessions up to `run_ms`.
    fn evaluated(at_ms: i64, run_ms: Option<i64>) -> HeatEvaluationRow {
        HeatEvaluationRow {
            repo: "/fixture/demo".to_owned(),
            at_ms: Some(at_ms),
            run_ms,
            tried_ms: at_ms,
            took_ms: Some(5),
            error: None,
        }
    }

    /// #248: a session newer than the watermark makes the evaluation due once it ended
    /// `SETTLE_MS` ago, not before; one the watermark covers does not; never when the clock went
    /// back behind the last try (`mutant_heat_finished_session_not_due` ignores the session).
    #[test]
    fn a_finished_session_makes_an_evaluation_due_once_it_settled() {
        let last = evaluated(T, Some(T - DAY_MS));
        let ended = T + 10 * MINUTE;
        assert!(!due(Some(&last), Some(ended), ended), "just ended");
        assert!(
            !due(Some(&last), Some(ended), ended + SETTLE_MS - 1),
            "settling"
        );
        assert!(due(Some(&last), Some(ended), ended + SETTLE_MS));
        assert!(due(Some(&last), Some(ended), ended + 3 * SETTLE_MS));
        // Without a watermark, any finished session is newer.
        let none = evaluated(T, None);
        assert!(due(Some(&none), Some(ended), ended + SETTLE_MS));
        // A session the last evaluation saw is not new.
        assert!(!due(Some(&last), Some(T - DAY_MS), T + 5 * MINUTE));
        assert!(!due(Some(&none), None, T + 5 * MINUTE));
        // The clock went back behind the last try.
        assert!(
            !due(Some(&last), Some(T - 10 * MINUTE), T - 1),
            "clock back"
        );
    }

    /// #248: what is due is decided from the stored row, not from the daemon's start: a row
    /// written a minute ago with no newer session is not due, whenever the daemon started; it
    /// is due a day after it, and a repository without a row is due at once
    /// (`mutant_heat_timer_at_start` ignores the row, so every start evaluates).
    #[test]
    fn a_restart_does_not_evaluate_again() {
        let now = T + 5 * DAY_MS;
        let last = evaluated(now - MINUTE, Some(now - DAY_MS));
        assert!(!due(Some(&last), Some(now - DAY_MS), now));
        assert!(!due(Some(&last), Some(now - DAY_MS), now + 10 * MINUTE));
        assert!(!due(
            Some(&last),
            Some(now - DAY_MS),
            now - MINUTE + DAY_MS - 1
        ));
        assert!(due(Some(&last), Some(now - DAY_MS), now - MINUTE + DAY_MS));
        assert!(due(None, None, now), "no row: never evaluated");
        assert!(due(None, Some(now - MINUTE), now));
    }

    /// #248: a failed try is not retried before `RETRY_MS`, even with a new session, and is
    /// retried then; its write keeps the last evaluation and the watermark (only the try and the
    /// error change), and a success writes none (`mutant_heat_failed_evaluation_retries_every_tick`
    /// ignores the error).
    #[test]
    fn a_failed_evaluation_is_retried_after_an_hour() {
        let ok = evaluated(T, Some(T - MINUTE));
        let failed_at = T + 30 * MINUTE;
        let ended = T + 20 * MINUTE;
        assert!(due(Some(&ok), Some(ended), failed_at), "the try that fails");

        let outcome: Result<(), String> = Err("the store is busy".to_owned());
        let write = failure("/fixture/demo", failed_at, &outcome);
        assert_eq!(
            write,
            Some(Write::HeatEvaluationFailed {
                repo: "/fixture/demo".to_owned(),
                at_ms: failed_at,
                error: "the store is busy".to_owned(),
            })
        );
        assert_eq!(
            failure("/fixture/demo", failed_at, &Ok::<(), String>(())),
            None
        );

        // The row as `Write::HeatEvaluationFailed` leaves it.
        let failed = HeatEvaluationRow {
            tried_ms: failed_at,
            error: Some("the store is busy".to_owned()),
            ..ok.clone()
        };
        assert_eq!((failed.at_ms, failed.run_ms), (ok.at_ms, ok.run_ms));
        for now in [failed_at, failed_at + MINUTE, failed_at + RETRY_MS - 1] {
            assert!(!due(Some(&failed), Some(ended), now), "{now}");
        }
        assert!(due(Some(&failed), Some(ended), failed_at + RETRY_MS));
        // A failure before the first evaluation is retried after the hour too.
        let never = HeatEvaluationRow {
            at_ms: None,
            run_ms: None,
            ..failed.clone()
        };
        assert!(!due(Some(&never), None, failed_at + RETRY_MS - 1));
        assert!(due(Some(&never), None, failed_at + RETRY_MS));
    }
}
