//! `bosun heat metrics` and `bosun heat` as Markdown (#11, part D).
//!
//! `heat metrics`: one document per identity, the metrics of `heat.metrics` in one table, in
//! the order the daemon gives them. Each row says whether it is exact or an estimate (with the
//! ratio of bytes to tokens it was made with) and whether it compares across runners. It prints
//! numbers and draws no conclusions. A share in parts per million prints as a percent with one
//! decimal; every other value is printed in full in its own unit.
//!
//! `heat`: one document per identity, its proposals of `heat.list` in one table, one row each:
//! its metric and unit, current value, threshold, target, window (dates, UTC) and sample, all
//! exact, and apart, in a column whose header says so, the estimated impact in eqv tokens
//! (empty when there is none). For a landed or measured proposal, how and when it landed, and
//! for a measured one the follow-up: the after value (the figure compared at the baseline's
//! sample when the metric was scaled, marked so; the value column is the before), the outcome,
//! the guard's before and after, the definition drift and a confounder when there is one. Below
//! the table, one line per detector with what the planner did with its proposals and the
//! acceptance rate (`n/a` when none was decided yet; pending proposals are in no rate), then one
//! line per detector flagged as a candidate for removal, then the first
//! [`EVIDENCE_LINES`] evidence lines of each proposal, as stored (redacted). A sighting (listed
//! with `--sightings`) is a row of state `sighting`. Under the table, or under "No proposal.",
//! one line per repository asked: when it was last evaluated (or that it never was) and, when
//! its last try failed, the error; then, without `--sightings`, how many sightings wait.
//!
//! `heat evaluate`: one document per identity, one row per repository with the counts of
//! `heat.evaluate`, whether it was fresh and its error, then one line per detector silent below
//! its minimum sample.

use std::fmt::Write as _;

use bosun_api::{HeatEvaluation, HeatMetric, HeatMetrics, HeatProposals, ProposalView};

use super::{Table, repo};
use crate::time;

/// A value in its unit: a share in ppm as a percent with one decimal, else the integer.
fn value(metric: &HeatMetric) -> String {
    if metric.unit == "ppm" {
        // Integer arithmetic: tenths of a percent are ppm / 1000, rounded half up.
        let tenths = (metric.value + 500) / 1000;
        format!("{}.{}%", tenths / 10, tenths % 10)
    } else {
        metric.value.to_string()
    }
}

/// Whether the figure is exact or an estimate, with the estimate's ratio.
fn exactness(metric: &HeatMetric) -> String {
    if bosun_mutant::mutant!("mutant_heat_metrics_md_estimate_unlabelled") {
        // Mutant (`mutant_heat_metrics_md_estimate_unlabelled`): every row says `exact`.
        return "exact".to_owned();
    }
    if metric.estimate {
        match metric.bytes_per_token {
            Some(ratio) => format!("estimate (bytes_per_token = {ratio})"),
            None => "estimate".to_owned(),
        }
    } else {
        "exact".to_owned()
    }
}

/// One identity's heat metrics.
pub(crate) fn heat_metrics(metrics: &HeatMetrics, out: &mut String) {
    let _ = writeln!(out, "# bosun heat metrics: {}\n", metrics.identity);
    let scope = metrics
        .repo
        .as_ref()
        .map_or_else(|| "every repository".to_owned(), |r| repo(Some(r)));
    let _ = writeln!(
        out,
        "Range: {} to {} (end excluded). Scope: {scope}.\n",
        time::format(metrics.from_ms),
        time::format(metrics.to_ms)
    );
    if metrics.metrics.is_empty() {
        out.push_str("Nothing in the range: no metric has a sample.\n");
        return;
    }
    let mut table = Table::new(&[
        ("repository", false),
        ("provider", false),
        ("kind", false),
        ("metric", false),
        ("value", true),
        ("unit", false),
        ("total", true),
        ("sample", true),
        ("exact or estimate", false),
        ("comparable across runners", false),
    ]);
    for metric in &metrics.metrics {
        table.row(vec![
            repo(Some(&metric.repo)),
            metric.provider.clone(),
            metric.kind.clone().unwrap_or_default(),
            metric.id.clone(),
            value(metric),
            metric.unit.clone(),
            metric.total.to_string(),
            format!("{} {}", metric.sample, metric.sample_unit),
            exactness(metric),
            if metric.runner_comparable {
                "yes"
            } else {
                "no, within one provider"
            }
            .to_owned(),
        ]);
    }
    table.render(out);
}

/// The evidence lines printed per proposal.
const EVIDENCE_LINES: usize = 3;

/// A time as its date, UTC.
fn date(ms: i64) -> String {
    time::format(ms).chars().take(10).collect()
}

/// The after cell: the compared figure, marked as scaled when it was, else the value.
fn after(p: &ProposalView) -> String {
    match (p.after_scaled, p.after_value) {
        (Some(scaled), Some(value)) => format!("{scaled} (scaled from {value})"),
        (Some(scaled), None) => format!("{scaled} (scaled)"),
        (None, Some(value)) => value.to_string(),
        (None, None) => String::new(),
    }
}

fn optional(value: Option<i64>) -> String {
    value.map_or_else(String::new, |v| v.to_string())
}

/// The detectors' lines: their acceptance, then their flags.
fn detectors(list: &HeatProposals, out: &mut String) {
    acceptance(list, out);
    flags(list, out);
}

/// One line per detector, in the order given: the acceptance rate of its proposals and their
/// decisions, then a blank line; nothing without a detector.
fn acceptance(list: &HeatProposals, out: &mut String) {
    // Mutant (`mutant_heat_list_drops_acceptance`): no acceptance line is printed.
    if list.detectors.is_empty() || bosun_mutant::mutant!("mutant_heat_list_drops_acceptance") {
        return;
    }
    for d in &list.detectors {
        let rate = d
            .acceptance_pct
            .map_or_else(|| "n/a".to_owned(), |pct| format!("{pct}%"));
        let _ = writeln!(
            out,
            "acceptance: {} {rate} ({} accepted, {} ignored, {} rejected, {} pending)",
            d.detector, d.accepted, d.ignored, d.dismissed, d.pending
        );
    }
    out.push('\n');
}

/// One line per detector flagged as a candidate for removal, then a blank line; nothing when
/// none is.
fn flags(list: &HeatProposals, out: &mut String) {
    let mut flagged = false;
    for d in &list.detectors {
        let Some(reason) = &d.flagged else {
            continue;
        };
        flagged = true;
        let _ = writeln!(
            out,
            "candidate for removal: {} ({reason}: {} of {} measured moved, {} dismissed)",
            d.detector, d.improved, d.measured, d.dismissed
        );
    }
    if flagged {
        out.push('\n');
    }
}

/// One line per repository asked, its last evaluation and the error of its last try; then,
/// unless the sightings were listed (`sightings`), how many wait. Nothing when there is neither.
fn evaluations(list: &HeatProposals, sightings: bool, out: &mut String) {
    for e in &list.evaluations {
        let mut line = match e.at_ms {
            Some(at) => format!(
                "- {}: last evaluated {}",
                repo(Some(&e.repo)),
                time::format(at)
            ),
            None => format!("- {}: never evaluated", repo(Some(&e.repo))),
        };
        // Mutant (`mutant_cli_heat_hides_the_failed_evaluation`): the error is left out.
        if let Some(error) = e
            .error
            .as_deref()
            .filter(|_| !bosun_mutant::mutant!("mutant_cli_heat_hides_the_failed_evaluation"))
        {
            let _ = write!(line, "; the last try failed: {}", super::escape(error));
        }
        let _ = writeln!(out, "{line}");
    }
    if !list.evaluations.is_empty() {
        out.push('\n');
    }
    if list.waiting > 0 && !sightings {
        let _ = writeln!(
            out,
            "{} sighting{} wait{} for a second evaluation after a finished session (--sightings \
             lists them).\n",
            list.waiting,
            if list.waiting == 1 { "" } else { "s" },
            if list.waiting == 1 { "s" } else { "" },
        );
    }
}

/// One identity's heat proposals; `sightings` says the sightings were asked for.
pub(crate) fn heat_proposals(list: &HeatProposals, sightings: bool, out: &mut String) {
    let _ = writeln!(out, "# bosun heat: {}\n", list.identity);
    if list.proposals.is_empty() {
        out.push_str("No proposal.\n\n");
        detectors(list, out);
        evaluations(list, sightings, out);
        return;
    }
    // Mutant (`mutant_heat_list_drops_target`): the target column is left out.
    let target = !bosun_mutant::mutant!("mutant_heat_list_drops_target");
    let mut columns = vec![
        ("key", false),
        ("repository", false),
        ("provider", false),
        ("detector", false),
        ("subject", false),
        ("metric", false),
        ("unit", false),
        ("value", true),
        ("threshold", true),
    ];
    if target {
        columns.push(("target", true));
    }
    columns.extend([
        ("window from", false),
        ("window to", false),
        ("sample", true),
        ("state", false),
        ("impact, eqv tokens (estimate)", true),
        ("landed", false),
        ("after", true),
    ]);
    // Mutant (`mutant_heat_list_drops_outcome`): the outcome column is left out.
    let outcome = !bosun_mutant::mutant!("mutant_heat_list_drops_outcome");
    if outcome {
        columns.push(("outcome", false));
    }
    columns.extend([
        ("guard", false),
        ("guard before", true),
        ("guard after", true),
        ("drift", true),
        ("confounder", false),
    ]);
    let mut table = Table::new(&columns);
    for p in &list.proposals {
        let mut cells = vec![
            p.key.clone(),
            repo(Some(&p.repo)),
            p.provider.clone(),
            p.detector.clone(),
            p.subject.clone(),
            p.metric.clone(),
            p.unit.clone(),
            p.baseline_value.to_string(),
            p.threshold.to_string(),
        ];
        if target {
            cells.push(p.target_value.to_string());
        }
        cells.extend([
            date(p.window_from_ms),
            date(p.window_to_ms),
            p.sample.to_string(),
            p.state.clone(),
            p.impact_eqv_estimate
                .map_or_else(String::new, |i| i.to_string()),
            match (&p.landed_how, p.landed_ms) {
                (Some(how), Some(at)) => format!("{how} {}", date(at)),
                (Some(how), None) => how.clone(),
                _ => String::new(),
            },
            after(p),
        ]);
        if outcome {
            cells.push(p.outcome.clone().unwrap_or_default());
        }
        cells.extend([
            p.guard_metric.clone().unwrap_or_default(),
            optional(p.guard_baseline),
            optional(p.guard_after),
            optional(p.drift),
            p.confounder.clone().unwrap_or_default(),
        ]);
        table.row(cells);
    }
    table.render(out);
    detectors(list, out);
    evaluations(list, sightings, out);
    for p in &list.proposals {
        if p.evidence.is_empty() {
            continue;
        }
        let _ = writeln!(out, "Evidence of {}:\n", p.key);
        for line in p.evidence.iter().take(EVIDENCE_LINES) {
            let _ = writeln!(out, "- {}", super::escape(line));
        }
        if p.evidence.len() > EVIDENCE_LINES {
            let _ = writeln!(out, "- ({} more)", p.evidence.len() - EVIDENCE_LINES);
        }
        out.push('\n');
    }
}

/// One identity's `heat evaluate`: a row per repository, then the silent detectors.
pub(crate) fn heat_evaluation(evaluation: &HeatEvaluation, out: &mut String) {
    let _ = writeln!(out, "# bosun heat evaluate: {}\n", evaluation.identity);
    let _ = writeln!(out, "Evaluated at {}.\n", time::format(evaluation.at_ms));
    if evaluation.repos.is_empty() {
        out.push_str("No repository.\n");
        return;
    }
    let mut table = Table::new(&[
        ("repository", false),
        ("findings", true),
        ("new sightings", true),
        ("promoted", true),
        ("waiting", true),
        ("held back", true),
        ("seen", true),
        ("forgotten", true),
        ("expired", true),
        ("landed", true),
        ("measured", true),
        ("fresh", false),
        ("error", false),
    ]);
    for r in &evaluation.repos {
        table.row(vec![
            repo(Some(&r.repo)),
            r.findings.to_string(),
            r.sightings.to_string(),
            r.promoted.to_string(),
            r.waiting.to_string(),
            r.held_back.to_string(),
            r.seen.to_string(),
            r.forgotten.to_string(),
            r.expired.to_string(),
            r.landed.to_string(),
            r.measured.to_string(),
            if r.fresh { "yes" } else { "no" }.to_owned(),
            r.error.clone().unwrap_or_default(),
        ]);
    }
    table.render(out);
    let mut silent = false;
    for r in &evaluation.repos {
        for i in &r.insufficient {
            silent = true;
            let mut line = format!(
                "- insufficient: {} ({}) in {}: {} closed items, {} run sessions",
                i.detector,
                i.provider,
                repo(Some(&r.repo)),
                i.closed_items,
                i.run_sessions
            );
            if let Some(reason) = &i.reason {
                let _ = write!(line, "; {}", super::escape(reason));
            }
            let _ = writeln!(out, "{line}");
        }
    }
    if silent {
        out.push('\n');
    }
}
