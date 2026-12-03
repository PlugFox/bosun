//! The reconciliation of heat (#11, part D): one evaluation's [`Finding`]s of one repository
//! against the proposals stored for it, as the writes that bring the store up to date. Pure: no
//! I/O, no clock (`now_ms` is given).
//!
//! - A **sighting** is a row `open` with `seen_count = 1`, what [`Write::ProposalOpened`]
//!   stores; a **proposal** is a row with `seen_count >= 2`. A finding becomes a proposal only
//!   when a second evaluation **that saw a newly finished session** of the loop in its
//!   repository finds it again: a sighting such an evaluation does not find again is forgotten
//!   (`expired`, never listed and never counted).
//! - An evaluation is **fresh** when its repository finished a session since the last one
//!   ([`reconcile_fresh`]). Only a fresh one counts what it finds again: one that is not opens
//!   new sightings but promotes none (it counts them as `waiting`), forgets none and adds
//!   nothing to a proposal's `seen_count`, so two evaluations over the same data count as one.
//!   The expiry of proposals, the landings and the follow-ups do not depend on it.
//! - A finding is matched with the rows by its dedup key ([`dedup_key`]); a subject never has
//!   two active rows. A finding of an `open` proposal or a `published` one is seen again; a
//!   `landed` one is left untouched (its frozen window is the follow-up's baseline).
//! - After a dismissal or a follow-up that did not move the metric the key is in cooldown for
//!   [`COOLDOWN_MS`]: its findings are dropped. Nothing is written that the store would refuse,
//!   since a refused write fails the whole batch.
//! - Promotions are rate-limited: at most [`MAX_NEW`] per evaluation and [`MAX_ACTIVE`] active
//!   proposals per repository, the largest estimated impact first, then by key. A candidate held
//!   back stays a sighting and is a candidate again at the next fresh evaluation that sees it.
//!   With evaluations as frequent as finished sessions, [`MAX_ACTIVE`] is the limit that binds.
//! - An `open` proposal not seen for two window lengths expires; `published` and `landed` ones
//!   never do.
//! - Evidence is stored as redacted lines, a JSON array of at most [`EVIDENCE_CAP`] bytes.
//! - A new sighting of a file or a directory keeps, in its `params_json`, the `subject_path`
//!   the repository names its subject by ([`name_subjects`], #249): the subject itself is the
//!   canonical key the ingest made of the path (under the Windows style lower case and `\`).

use std::collections::{BTreeMap, BTreeSet};

use bosun_core::proposal::{
    COOLDOWN_MS, ProposalState, SubjectKind, dedup_key, proposal_key, starts_cooldown,
};
use bosun_core::publish::redact;
use bosun_core::{canonical_path, style_of};
use bosun_store::{NewProposal, ProposalRow, ProposalStep, Write};

use crate::detect::{BUDGET_STOPS, Finding, MIN_PARSER_VERSION, is_tool};
use crate::estimate::BYTES_PER_TOKEN;

/// The proposals one evaluation of a repository promotes at most.
pub const MAX_NEW: usize = 3;
/// The active proposals (`open` with `seen_count >= 2`, `published`, `landed`) of a repository
/// at most.
pub const MAX_ACTIVE: usize = 10;
/// The largest stored evidence array, in bytes.
pub const EVIDENCE_CAP: usize = 4096;

/// What one reconciliation did, in counts: the evaluation's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    /// The findings reconciled.
    pub findings: u64,
    /// New sightings opened.
    pub sightings: u64,
    /// Sightings seen again and promoted to proposals.
    pub promoted: u64,
    /// Sightings seen again the limits held back.
    pub held_back: u64,
    /// Sightings seen again by an evaluation that is not fresh, left as they are.
    pub waiting: u64,
    /// Proposals seen again.
    pub seen: u64,
    /// Sightings not seen again, expired.
    pub forgotten: u64,
    /// Open proposals not seen for two windows, expired.
    pub expired: u64,
    /// Findings dropped because their key is in cooldown.
    pub cooled_down: u64,
    /// Findings of a subject kind no proposal has, or a second finding of one key.
    pub skipped: u64,
    /// Proposals whose remedy landed ([`crate::link`]).
    pub landed: u64,
    /// Landed proposals whose follow-up was measured ([`crate::measure`]).
    pub measured: u64,
}

/// The writes of one reconciliation and its summary.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reconciled {
    pub writes: Vec<Write>,
    pub summary: Summary,
}

/// A sighting seen again, waiting for a slot.
struct Candidate<'a> {
    key: &'a str,
    impact: Option<u64>,
}

fn is_sighting(row: &ProposalRow) -> bool {
    row.state == ProposalState::Open && row.seen_count < 2
}

/// The writes that reconcile `findings`, one fresh evaluation of one repository, with
/// `existing`, the stored rows of that repository in every state, at `now_ms`: the
/// [`reconcile_fresh`] of an evaluation that saw a newly finished session. Deterministic for
/// equal input.
#[must_use]
pub fn reconcile(findings: &[Finding], existing: &[ProposalRow], now_ms: i64) -> Reconciled {
    reconcile_fresh(findings, existing, now_ms, true)
}

/// [`reconcile`] for an evaluation that is `fresh` (it saw a session of the repository that
/// finished since the last evaluation) or not. One that is not promotes no sighting (each found
/// again is `waiting`), forgets none and writes no [`Write::ProposalSeen`] for a proposal found
/// again (which still counts as found, so it does not expire).
#[must_use]
// Long: the rules in order, each a few lines.
#[allow(clippy::too_many_lines)]
pub fn reconcile_fresh(
    findings: &[Finding],
    existing: &[ProposalRow],
    now_ms: i64,
    fresh: bool,
) -> Reconciled {
    // Mutant (`mutant_heat_stale_evaluation_promotes`): every evaluation is fresh.
    let fresh = fresh || bosun_mutant::mutant!("mutant_heat_stale_evaluation_promotes");
    let mut summary = Summary::default();
    let mut writes = Vec::new();

    let mut active: BTreeMap<&str, &ProposalRow> = BTreeMap::new();
    let mut cooldown: BTreeMap<&str, i64> = BTreeMap::new();
    for row in existing {
        if bosun_core::proposal::is_active(row.state) {
            active.insert(&row.dedup_key, row);
        }
        if starts_cooldown(row.state, row.outcome) {
            let ended = match row.state {
                ProposalState::Dismissed => row.dismissed_ms,
                _ => row.measured_ms,
            };
            if let Some(ended) = ended {
                let latest = cooldown.entry(&row.dedup_key).or_insert(ended);
                *latest = (*latest).max(ended);
            }
        }
    }

    let mut matched: BTreeSet<&str> = BTreeSet::new();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    for finding in findings {
        summary.findings += 1;
        let Some(kind) = SubjectKind::parse(finding.subject_kind) else {
            summary.skipped += 1;
            continue;
        };
        let key = dedup_key(
            finding.detector.id,
            &finding.provider,
            kind,
            &finding.subject,
            style_of(&finding.repo),
        );
        if !keys.insert(key.clone()) {
            summary.skipped += 1;
            continue;
        }
        if cooldown
            .get(key.as_str())
            .is_some_and(|ended| now_ms - ended < COOLDOWN_MS)
        {
            summary.cooled_down += 1;
            continue;
        }
        // Mutant (`mutant_heat_reconcile_no_dedup`): an active row of the same key is ignored
        // and a new sighting is opened.
        let row = if bosun_mutant::mutant!("mutant_heat_reconcile_no_dedup") {
            None
        } else {
            active.get(key.as_str()).copied()
        };
        if let Some(row) = row {
            matched.insert(&row.dedup_key);
            match row.state {
                ProposalState::Landed => {}
                _ if is_sighting(row) && !fresh => summary.waiting += 1,
                _ if is_sighting(row) => candidates.push(Candidate {
                    key: &row.key,
                    impact: finding.impact_eqv_estimate,
                }),
                _ if !fresh => {}
                _ => {
                    summary.seen += 1;
                    writes.push(Write::ProposalSeen {
                        key: row.key.clone(),
                        at_ms: now_ms,
                    });
                }
            }
            continue;
        }
        summary.sightings += 1;
        let new = opened(finding, kind, &key, now_ms);
        // Mutant (`mutant_heat_propose_on_first_sight`): a new finding is opened and promoted
        // at once.
        let promote =
            bosun_mutant::mutant!("mutant_heat_propose_on_first_sight").then(|| new.key.clone());
        writes.push(Write::ProposalOpened(new));
        if let Some(key) = promote {
            writes.push(Write::ProposalSeen { key, at_ms: now_ms });
        }
    }

    let mut active_count = 0;
    for row in existing {
        if !bosun_core::proposal::is_active(row.state) || is_sighting(row) {
            continue;
        }
        let window = row.window_to_ms - row.window_from_ms;
        let stale = row.state == ProposalState::Open
            && !matched.contains(row.dedup_key.as_str())
            && now_ms - row.last_seen_ms > 2 * window;
        // Mutant (`mutant_heat_expire_never`): no proposal expires.
        if stale && !bosun_mutant::mutant!("mutant_heat_expire_never") {
            summary.expired += 1;
            writes.push(expired(row, now_ms));
        } else {
            active_count += 1;
        }
    }
    for row in existing {
        if fresh && is_sighting(row) && !matched.contains(row.dedup_key.as_str()) {
            summary.forgotten += 1;
            writes.push(expired(row, now_ms));
        }
    }

    // The largest estimated impact first (`None` last), then by key.
    candidates.sort_by(|a, b| {
        let impact = |c: &Candidate<'_>| c.impact.map_or((1, 0), |v| (0, u64::MAX - v));
        impact(a).cmp(&impact(b)).then_with(|| a.key.cmp(b.key))
    });
    // Mutant (`mutant_heat_no_rate_limit`): every candidate is promoted.
    let slots = if bosun_mutant::mutant!("mutant_heat_no_rate_limit") {
        candidates.len()
    } else {
        MAX_NEW.min(MAX_ACTIVE.saturating_sub(active_count))
    };
    for (n, candidate) in candidates.iter().enumerate() {
        if n < slots {
            summary.promoted += 1;
            writes.push(Write::ProposalSeen {
                key: candidate.key.to_owned(),
                at_ms: now_ms,
            });
        } else {
            summary.held_back += 1;
        }
    }

    Reconciled { writes, summary }
}

fn expired(row: &ProposalRow, now_ms: i64) -> Write {
    Write::ProposalStep {
        key: row.key.clone(),
        step: ProposalStep::Expired,
        at_ms: now_ms,
    }
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The sighting `finding` opens under `dedup`.
fn opened(finding: &Finding, kind: SubjectKind, dedup: &str, now_ms: i64) -> NewProposal {
    // A tool detector's figures exist from one parser version on: part of the snapshot.
    let params_json = match (finding.impact_eqv_estimate, is_tool(finding.detector)) {
        (Some(_), _) => serde_json::json!({
            "bytes_per_token": BYTES_PER_TOKEN,
            "impact_bytes": finding.impact_bytes,
        })
        .to_string(),
        (None, true) => serde_json::json!({
            "min_parser_version": MIN_PARSER_VERSION,
            "impact_bytes": finding.impact_bytes,
        })
        .to_string(),
        (None, false) => "{}".to_owned(),
    };
    // Mutant (`mutant_heat_proposal_key_without_repo`): the key hashes the dedup key alone, so
    // two repositories that find one subject in one evaluation compute one key.
    let keyed = if bosun_mutant::mutant!("mutant_heat_proposal_key_without_repo") {
        dedup.to_owned()
    } else {
        format!("{}\n{dedup}", finding.repo)
    };
    NewProposal {
        key: proposal_key(&keyed, now_ms),
        repo: finding.repo.clone(),
        provider: finding.provider.clone(),
        detector: finding.detector.id.to_owned(),
        detector_version: finding.detector.version,
        remedy: finding.detector.remedy.to_owned(),
        subject_kind: kind,
        subject: finding.subject.clone(),
        metric: finding.detector.metric.to_owned(),
        unit: finding.detector.unit.to_owned(),
        // Every trigger is exact; the impact estimate is its own labelled field.
        estimate: false,
        baseline_value: Some(signed(finding.value)),
        threshold: signed(finding.threshold),
        target_value: Some(signed(finding.target)),
        window: Some((finding.window_from_ms, finding.window_to_ms)),
        sample: finding.sample,
        guard: None,
        impact_eqv_estimate: finding.impact_eqv_estimate,
        params_json,
        evidence_json: evidence_json(&finding.evidence.lines()),
        at_ms: now_ms,
    }
}

/// The remedy shown for a stored proposal. B1 originally shared V1's class. Show the corrected
/// advice for those rows while retaining their stored evidence, detector version and key.
#[must_use]
pub fn proposal_remedy(row: &ProposalRow) -> &str {
    if row.detector == BUDGET_STOPS.id && row.remedy == "faster_verdict" {
        BUDGET_STOPS.remedy
    } else {
        &row.remedy
    }
}

/// The name the repository at path key `repo` gives the file or directory subject `subject`
/// (a canonical, repository-relative key): the tracked file of `tracked` whose canonical key
/// under [`style_of`]`(repo)` is `subject`, or for a directory the prefix of a tracked file under
/// it that is `subject`'s key. Without a listing or without a match (a file deleted, or never
/// tracked), `subject` with `\` replaced by `/`.
#[must_use]
pub fn subject_path(repo: &str, subject: &str, tracked: Option<&[String]>) -> String {
    let style = style_of(repo);
    let separator = match style {
        bosun_core::PathStyle::Windows => '\\',
        bosun_core::PathStyle::Unix => '/',
    };
    let named = tracked.into_iter().flatten().find_map(|path| {
        let key = canonical_path(path, style);
        if key == subject {
            return Some(path.clone());
        }
        let under = key
            .strip_prefix(subject)
            .is_some_and(|rest| rest.starts_with(separator));
        if !under {
            return None;
        }
        // The same-length prefix, checked: a case mapping may change a length.
        let prefix: String = path.chars().take(subject.chars().count()).collect();
        (canonical_path(&prefix, style) == subject).then_some(prefix)
    });
    // Mutant (`mutant_heat_subject_path_is_the_key`): the stored key is the name.
    if bosun_mutant::mutant!("mutant_heat_subject_path_is_the_key") {
        return subject.to_owned();
    }
    named.unwrap_or_else(|| subject.replace('\\', "/"))
}

/// Adds to each new sighting of a file or a directory among `writes` its `subject_path`
/// ([`subject_path`] over `tracked`, the repository's tracked files at `HEAD`) in its
/// `params_json`. The subject and the dedup key stay the canonical key: the dedup key is made
/// of it again at every evaluation and the follow-up finds the subject's reads by that exact
/// string, so only the name shown changes.
pub fn name_subjects(writes: &mut [Write], tracked: Option<&[String]>) {
    for write in writes {
        let Write::ProposalOpened(new) = write else {
            continue;
        };
        if !matches!(new.subject_kind, SubjectKind::File | SubjectKind::Dir) {
            continue;
        }
        let mut params: serde_json::Value =
            serde_json::from_str(&new.params_json).unwrap_or_else(|_| serde_json::json!({}));
        if let Some(map) = params.as_object_mut() {
            map.insert(
                "subject_path".to_owned(),
                subject_path(&new.repo, &new.subject, tracked).into(),
            );
            new.params_json = params.to_string();
        }
    }
}

/// `lines`, each redacted, as a JSON array of at most [`EVIDENCE_CAP`] bytes: while it is over,
/// its last line is dropped, and the dropped lines are counted in a last `... N more`.
fn evidence_json(lines: &[String]) -> String {
    // Mutant (`mutant_heat_evidence_unredacted`): the lines are written as the finding holds
    // them.
    let lines: Vec<String> = if bosun_mutant::mutant!("mutant_heat_evidence_unredacted") {
        lines.to_vec()
    } else {
        lines.iter().map(|l| redact(l)).collect()
    };
    let mut kept = lines.len();
    loop {
        let dropped = lines.len() - kept;
        let mut array: Vec<&str> = lines[..kept].iter().map(String::as_str).collect();
        let more = format!("... {dropped} more");
        if dropped > 0 {
            array.push(&more);
        }
        let json = serde_json::to_string(&array).unwrap_or_else(|_| "[]".to_owned());
        if json.len() <= EVIDENCE_CAP || kept == 0 {
            return json;
        }
        kept -= 1;
    }
}

#[cfg(test)]
pub(crate) mod tests;
