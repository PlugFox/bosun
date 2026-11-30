//! One evaluation of heat (#11, part D) for one repository: the window's rows of every
//! provider, the detectors run once over them ([`detect`], which groups by provider itself),
//! the landings of the stored proposals by the repository's done items ([`crate::link`]),
//! and the reconciliation of their findings with the stored proposals ([`reconcile`]); then the
//! follow-up of each landed proposal that is due ([`measure`]), over its frozen window and the
//! window after its landing, each read again. The only part of heat's proposals that reads the
//! store; it writes nothing: the daemon, the store's single writer, writes the returned batch in
//! one transaction.
//!
//! An evaluation is **fresh** when the repository finished a session of the loop since the last
//! stored evaluation ([`newest_session`] against the stored watermark, #248), at least
//! [`SETTLE_MS`] ago (#263); only a fresh one
//! counts its findings again ([`crate::reconcile_fresh`]). The batch ends with the
//! [`Write::HeatEvaluated`] that stores the evaluation and its watermark, so the proposals and
//! the watermark are written in one transaction.

use bosun_core::PriceTable;
use bosun_core::proposal::ProposalState;
use bosun_core::{State, canonical_path, style_of};
use bosun_store::{ItemHistory, ProposalRow, Reader, RunCommitRow, ToolRow, UsageRow, Write};

use crate::detect::{Insufficient, Thresholds, detect};
use crate::exact::Scope;
use crate::followup::measure;
use crate::landing::{LinkItem, plan};
use crate::metrics::Inputs;
use crate::reconcile::Summary;

/// The window an evaluation looks at: the 14 days before it.
pub const WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1000;

/// The margin after a session of the loop ended before it counts for freshness (#263): a
/// session counts only once it ended this long ago, so that the ingest of its transcript has
/// had time (the ingest runs on its own schedule, its watcher and its periodic scan, not with
/// the end of the session). [`evaluate`] reads the newest session up to `now_ms - SETTLE_MS`,
/// whoever starts it, so an unsettled session stays newer than the stored watermark; the
/// daemon's timer evaluates a repository once its newest session settled.
pub const SETTLE_MS: i64 = 2 * 60 * 1000;

/// What one evaluation of one repository found and would write.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Evaluation {
    /// The batch to write, in one transaction.
    pub writes: Vec<Write>,
    pub summary: Summary,
    /// The detectors silent below the minimum sample, per provider.
    pub insufficient: Vec<Insufficient>,
    /// Whether the evaluation saw a session of the repository that finished since the last
    /// stored one (or is the first): only then is a finding counted again.
    pub fresh: bool,
    /// The newest finished session of the repository it saw ([`newest_session`]), its
    /// watermark.
    pub run_ms: Option<i64>,
}

/// The `ended_ms` of the newest session of the loop of the repository at path key `repo` that
/// finished at or before `now_ms`; `None` when none did. The evaluation and the daemon's timer
/// both compare it with the stored watermark.
///
/// # Errors
///
/// A store error.
pub async fn newest_session(
    reader: &Reader,
    repo: &str,
    now_ms: i64,
) -> Result<Option<i64>, bosun_store::Error> {
    reader.newest_run_end(repo, now_ms).await
}

/// Evaluates the repository at path key `repo` at `now_ms`, over `[now_ms - WINDOW_MS,
/// now_ms)`, with the default thresholds. `documents` are the repository's tracked documents
/// (repository-relative, `/`-separated), as the daemon listed them now; `None` when they could
/// not be listed, which leaves U1 `insufficient`. A follow-up's windows see the same listing.
/// `tracked` is every tracked file of the same listing, which names the file and directory
/// subjects of the new sightings ([`crate::name_subjects`]); `None` names them by their keys.
/// The batch ends with [`Write::HeatEvaluated`] (its `took_ms` is `None`: the daemon measures
/// it), also when it is otherwise empty.
///
/// # Errors
///
/// A store error of one of the reads.
pub async fn evaluate(
    reader: &Reader,
    repo: &str,
    documents: Option<Vec<String>>,
    tracked: Option<&[String]>,
    now_ms: i64,
) -> Result<Evaluation, bosun_store::Error> {
    let documents = documents.as_deref();
    let from_ms = now_ms - WINDOW_MS;
    let (table, usage) = reader.usage(from_ms, now_ms).await?;
    let calls = reader.tool_calls(from_ms, now_ms).await?;
    let histories = reader.item_histories(from_ms, now_ms).await?;
    let run_commits = reader.run_commits(from_ms, now_ms).await?;
    let inputs = Inputs {
        table: &table,
        usage: &usage,
        calls: &calls,
        histories: &histories,
        run_commits: &run_commits,
        documents,
    };
    let scope = Scope {
        from_ms,
        to_ms: now_ms,
        repo: Some(repo),
    };
    let detection = detect(&inputs, scope, &Thresholds::default());
    let existing = reader.proposals(Some(repo)).await?;
    // Only a settled session counts (#263). Mutant (`mutant_heat_fresh_unsettled`): no margin,
    // so a session that ended a moment ago is fresh before its transcript is ingested.
    let settled_ms = if bosun_mutant::mutant!("mutant_heat_fresh_unsettled") {
        now_ms
    } else {
        now_ms - SETTLE_MS
    };
    let newest = newest_session(reader, repo, settled_ms).await?;
    // An absent watermark is older than any session (`None < Some`).
    let fresh = match reader.heat_evaluation(repo).await? {
        Some(last) if last.at_ms.is_some() => newest > last.run_ms,
        _ => true,
    };

    // The done items of the repository, read only when a proposal could land.
    let mut done = Vec::new();
    if existing.iter().any(|row| {
        row.seen_count >= 2 && matches!(row.state, ProposalState::Open | ProposalState::Published)
    }) {
        let style = style_of(repo);
        let key = canonical_path(repo, style);
        for stored in reader.items(false).await? {
            if !matches!(stored.item.state, State::Done(_))
                || canonical_path(&stored.repo, style) != key
            {
                continue;
            }
            let done_ms = reader
                .transitions(&stored.item.id)
                .await?
                .iter()
                .rev()
                .find(|t| t.to == "done")
                .map(|t| t.ts_ms);
            let body = reader.snapshot(&stored.item.id).await?.map(|s| s.body);
            let landing = reader.landing(&stored.item.id).await?;
            done.push((stored, done_ms, body, landing));
        }
    }
    let items: Vec<LinkItem<'_>> = done
        .iter()
        .map(|(item, done_ms, body, landing)| LinkItem {
            item,
            done_ms: *done_ms,
            body: body.as_deref(),
            landing: landing.as_ref(),
        })
        .collect();
    let mut reconciled = plan(&detection.findings, &existing, &items, now_ms, fresh);
    crate::reconcile::name_subjects(&mut reconciled.writes, tracked);
    // The follow-ups. A row landed by this batch is not due yet (one window after its landing),
    // and `plan` gives a landed row no other write.
    for row in existing.iter().filter(|row| due(row, now_ms)) {
        let (Some(landed_ms), Some(_)) = (row.landed_ms, row.followup_due_ms) else {
            continue;
        };
        let length = row.window_to_ms - row.window_from_ms;
        let before = Window::read(reader, row.window_from_ms, row.window_to_ms).await?;
        let after_to = now_ms.min(landed_ms + 2 * length);
        let after = Window::read(reader, landed_ms, after_to.max(landed_ms)).await?;
        if let Some(write) = measure(
            row,
            &before.inputs(documents),
            &after.inputs(documents),
            now_ms,
        ) {
            reconciled.summary.measured += 1;
            reconciled.writes.push(write);
        }
    }
    reconciled.writes.push(Write::HeatEvaluated {
        repo: repo.to_owned(),
        at_ms: now_ms,
        run_ms: newest,
        took_ms: None,
    });
    Ok(Evaluation {
        writes: reconciled.writes,
        summary: reconciled.summary,
        insufficient: detection.insufficient,
        fresh,
        run_ms: newest,
    })
}

/// Whether the follow-up of `row` is due at `now_ms`.
fn due(row: &ProposalRow, now_ms: i64) -> bool {
    row.state == ProposalState::Landed && row.followup_due_ms.is_some_and(|due| due <= now_ms)
}

/// The rows of one window, each reader read once.
struct Window {
    table: PriceTable,
    usage: Vec<UsageRow>,
    calls: Vec<ToolRow>,
    histories: Vec<ItemHistory>,
    run_commits: Vec<RunCommitRow>,
}

impl Window {
    async fn read(reader: &Reader, from_ms: i64, to_ms: i64) -> Result<Self, bosun_store::Error> {
        let (table, usage) = reader.usage(from_ms, to_ms).await?;
        Ok(Self {
            table,
            usage,
            calls: reader.tool_calls(from_ms, to_ms).await?,
            histories: reader.item_histories(from_ms, to_ms).await?,
            run_commits: reader.run_commits(from_ms, to_ms).await?,
        })
    }

    fn inputs<'a>(&'a self, documents: Option<&'a [String]>) -> Inputs<'a> {
        Inputs {
            table: &self.table,
            usage: &self.usage,
            calls: &self.calls,
            histories: &self.histories,
            run_commits: &self.run_commits,
            documents,
        }
    }
}

#[cfg(test)]
mod tests;
