//! The report as Markdown (#26, #27): one document per identity, the sections of
//! `report.exact` in order, then, under a heading of their own, those of `report.estimates`,
//! as GitHub-flavoured tables. It prints numbers and draws no conclusions.
//!
//! Token and message counts are printed in full; eqv is rounded to a whole token, the cost in
//! USD to 1/100 of a cent, shares and changes to a tenth of a percent. Long lists (context
//! windows, files, sessions) print their first [`LIMIT`] rows; the JSON has them all.

use std::fmt::Write as _;

use bosun_api::{
    Agreement, CheckTokens, CommitPeriod, Comparison, Estimates, RepoRef, Report, ResultCost,
    ScanState, TokenSums,
};
use serde::Serialize;

use crate::render::usd;

pub(crate) mod heat;
mod items;
pub(crate) mod reflect;
use crate::time;

/// The rows a long list prints.
const LIMIT: usize = 20;

/// The report of one identity, as `bosun report` prints it in JSON: the exact part and the
/// estimates, side by side and never mixed.
#[derive(Debug, Serialize)]
pub(crate) struct Document {
    pub(crate) exact: Report,
    pub(crate) estimates: Estimates,
}

/// One identity's report: the exact sections, then the estimates.
pub(crate) fn document(document: &Document, out: &mut String) {
    report(&document.exact, out);
    estimates(&document.estimates, out);
}

/// A Markdown table: a header row, an alignment row, the body.
struct Table {
    header: Vec<&'static str>,
    /// `true` for a right-aligned (numeric) column.
    right: Vec<bool>,
    rows: Vec<Vec<String>>,
}

impl Table {
    fn new(columns: &[(&'static str, bool)]) -> Self {
        Self {
            header: columns.iter().map(|(h, _)| *h).collect(),
            right: columns.iter().map(|(_, r)| *r).collect(),
            rows: Vec::new(),
        }
    }

    fn row(&mut self, cells: Vec<String>) {
        self.rows.push(cells);
    }

    fn render(&self, out: &mut String) {
        let line = |out: &mut String, cells: &mut dyn Iterator<Item = String>| {
            out.push('|');
            for cell in cells {
                let _ = write!(out, " {} |", escape(&cell));
            }
            out.push('\n');
        };
        line(out, &mut self.header.iter().map(|h| (*h).to_owned()));
        line(
            out,
            &mut self
                .right
                .iter()
                .map(|r| if *r { "---:" } else { "---" }.to_owned()),
        );
        for row in &self.rows {
            line(out, &mut row.iter().cloned());
        }
        out.push('\n');
    }
}

/// A cell's text with the column separator escaped and angle brackets as entities, so that a
/// model named `<synthetic>` is not read as an HTML tag.
fn escape(cell: &str) -> String {
    cell.replace('|', "\\|")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn eqv(value: f64) -> String {
    format!("{value:.0}")
}

/// `part / whole` as a percentage; empty when `whole` is zero.
fn share(part: f64, whole: f64) -> String {
    if whole > 0.0 {
        format!("{:.1}%", part / whole * 100.0)
    } else {
        String::new()
    }
}

fn change(value: Option<f64>) -> String {
    value.map_or_else(String::new, |c| format!("{:+.1}%", c * 100.0))
}

fn repo(repo: Option<&RepoRef>) -> String {
    match repo {
        Some(RepoRef {
            name: Some(name), ..
        }) => name.clone(),
        Some(RepoRef { name: None, path }) => path.clone(),
        None => "(no repository)".to_owned(),
    }
}

fn sum_cells(sums: &TokenSums) -> Vec<String> {
    vec![
        sums.messages.to_string(),
        sums.input.to_string(),
        sums.cache_write_5m.to_string(),
        sums.cache_write_1h.to_string(),
        sums.cache_read.to_string(),
        sums.output.to_string(),
        eqv(sums.eqv),
        usd(sums.cost),
    ]
}

const SUM_COLUMNS: [(&str, bool); 8] = [
    ("messages", true),
    ("input", true),
    ("cache write 5m", true),
    ("cache write 1h", true),
    ("cache read", true),
    ("output", true),
    ("eqv", true),
    ("cost USD", true),
];

/// One identity's report.
pub(crate) fn report(report: &Report, out: &mut String) {
    let _ = writeln!(out, "# bosun report: {}\n", report.identity);
    let scope = report
        .repo
        .as_ref()
        .map_or_else(|| "every repository".to_owned(), |r| repo(Some(r)));
    let _ = writeln!(
        out,
        "Range: {} to {} (end excluded). Scope: {scope}.\n",
        time::format(report.from_ms),
        time::format(report.to_ms)
    );
    let _ = writeln!(
        out,
        "Every number is exact: raw token counts from the transcripts, priced at the rates \
         valid at each message's time. Eqv is input-equivalent tokens of {}.\n",
        report.reference_model
    );
    total(report, out);
    categories(report, out);
    models(report, out);
    kinds(report, out);
    per_commit(report, out);
    context(report, out);
    health(report, out);
    unpriced(report, out);
    items::items(&report.items, out);
    items::lease_waits(&report.items, out);
    items::worktrees(&report.items, out);
    items::denied_calls(&report.items, out);
}

fn total(report: &Report, out: &mut String) {
    out.push_str("## Total\n\n");
    let mut table = Table::new(&[
        ("", false),
        ("sessions", true),
        ("messages", true),
        ("eqv", true),
        ("cost USD", true),
    ]);
    let sessions: u64 = report.by_kind.iter().map(|k| k.sessions).sum();
    let real = &report.total;
    table.row(vec![
        "real total".to_owned(),
        sessions.to_string(),
        real.messages.to_string(),
        eqv(real.eqv),
        usd(real.cost),
    ]);
    let old = &report.old_method;
    table.row(vec![
        "old method: the last usage block per session".to_owned(),
        old.sessions.to_string(),
        old.sums.messages.to_string(),
        eqv(old.sums.eqv),
        usd(old.sums.cost),
    ]);
    table.render(out);
    if old.sums.eqv > 0.0 {
        let _ = writeln!(
            out,
            "The real total is {:.1}x the old method's number.\n",
            real.eqv / old.sums.eqv
        );
    }
}

fn categories(report: &Report, out: &mut String) {
    out.push_str("## By category\n\n");
    let mut table = Table::new(&[
        ("category", false),
        ("tokens", true),
        ("eqv", true),
        ("share of eqv", true),
        ("cost USD", true),
    ]);
    for row in &report.by_category {
        table.row(vec![
            row.category.replace('_', " "),
            row.tokens.to_string(),
            eqv(row.eqv),
            share(row.eqv, report.total.eqv),
            usd(row.cost),
        ]);
    }
    table.render(out);
}

fn models(report: &Report, out: &mut String) {
    out.push_str("## By model\n\n");
    let mut columns = vec![("model", false)];
    columns.extend(SUM_COLUMNS);
    let mut table = Table::new(&columns);
    for row in &report.by_model {
        let mut cells = vec![row.model.clone()];
        cells.extend(sum_cells(&row.sums));
        table.row(cells);
    }
    let mut cells = vec!["total".to_owned()];
    cells.extend(sum_cells(&report.total));
    table.row(cells);
    table.render(out);
}

fn kinds(report: &Report, out: &mut String) {
    out.push_str("## By session kind\n\n");
    let mut table = Table::new(&[
        ("kind", false),
        ("sessions", true),
        ("messages", true),
        ("eqv", true),
        ("share of eqv", true),
        ("cost USD", true),
    ]);
    for row in &report.by_kind {
        table.row(vec![
            row.kind.clone(),
            row.sessions.to_string(),
            row.sums.messages.to_string(),
            eqv(row.sums.eqv),
            share(row.sums.eqv, report.total.eqv),
            usd(row.sums.cost),
        ]);
    }
    table.render(out);
}

fn period_cells(period: &CommitPeriod) -> [String; 3] {
    [
        period.commits.to_string(),
        eqv(period.eqv),
        period.eqv_per_commit.map_or_else(String::new, eqv),
    ]
}

fn per_commit(report: &Report, out: &mut String) {
    let section = &report.per_commit;
    out.push_str("## Eqv per commit\n\n");
    let _ = writeln!(
        out,
        "Eqv of the messages in a repository over its commits, both in the period; the \
         previous period is {} to {}.\n",
        time::format(section.previous_from_ms),
        time::format(section.previous_to_ms)
    );
    let mut table = Table::new(&[
        ("repository", false),
        ("commits", true),
        ("eqv", true),
        ("eqv per commit", true),
        ("previous commits", true),
        ("previous eqv", true),
        ("previous eqv per commit", true),
        ("change", true),
    ]);
    let mut add = |name: String, trend: &bosun_api::Trend| {
        let mut cells = vec![name];
        cells.extend(period_cells(&trend.current));
        cells.extend(period_cells(&trend.previous));
        cells.push(change(trend.change));
        table.row(cells);
    };
    for row in &section.rows {
        add(repo(row.repo.as_ref()), &row.trend);
    }
    add("in repositories".to_owned(), &section.attributed);
    table.render(out);
    if !section.scans.is_empty() {
        out.push_str("Commit reader:\n\n");
        for scan in &section.scans {
            let state = match &scan.state {
                ScanState::Pending => "not scanned yet".to_owned(),
                ScanState::Done => "scanned".to_owned(),
                ScanState::Failed { error } => format!("failed: {error}"),
            };
            let _ = writeln!(out, "- {}: {state}", repo(Some(&scan.repo)));
        }
        out.push('\n');
    }
}

fn check_cells(label: &str, tokens: &CheckTokens) -> Vec<String> {
    vec![
        label.to_owned(),
        tokens.input.to_string(),
        tokens.cache_write.to_string(),
        tokens.cache_read.to_string(),
        tokens.output.to_string(),
        tokens.total.to_string(),
    ]
}

/// `(ours - theirs) / theirs` as a signed percentage; empty when `theirs` is zero.
fn difference(ours: u64, theirs: u64) -> String {
    if theirs == 0 {
        return String::new();
    }
    #[allow(clippy::cast_precision_loss)] // Display only.
    let relative = (ours as f64 - theirs as f64) / theirs as f64 * 100.0;
    format!("{relative:+.1}%")
}

/// A signed count with its sign.
fn signed(n: i64) -> String {
    format!("{n:+}")
}

fn health(report: &Report, out: &mut String) {
    let health = &report.health;
    out.push_str("## Ingest health\n\n");
    out.push_str("Over the whole store, whatever the range.\n\n");
    let mut table = Table::new(&[
        ("parser version", false),
        ("files", true),
        ("files with a line count", true),
        ("lines", true),
        ("gaps", true),
        ("gaps per line", true),
    ]);
    let per_line = |gaps: u64, lines: u64| {
        #[allow(clippy::cast_precision_loss)] // Display only.
        let value = share(gaps as f64, lines as f64);
        value
    };
    for row in &health.versions {
        table.row(vec![
            row.parser_version.to_string(),
            row.files.to_string(),
            row.files_counted.to_string(),
            row.lines.to_string(),
            row.gaps.to_string(),
            per_line(row.gaps, row.lines),
        ]);
    }
    table.row(vec![
        "total".to_owned(),
        health.files.to_string(),
        health.files_counted.to_string(),
        health.lines.to_string(),
        health.gaps.to_string(),
        per_line(health.gaps, health.lines),
    ]);
    table.render(out);
    if health.files_counted < health.files {
        let _ = writeln!(
            out,
            "{} files were parsed before lines were counted; `bosun reingest` counts them.\n",
            health.files - health.files_counted
        );
    }

    agreement(&health.agreement, out);
}

fn agreement(agreement: &Agreement, out: &mut String) {
    out.push_str("### Agreement with the provider's own totals\n\n");
    let _ = writeln!(
        out,
        "Sessions with the provider's totals (the last `cost-state` record of the main \
         transcript) and a message in the range, main transcript plus sub-agents, over the \
         messages inside the provider's window (from its `startTime` to the last record before \
         the line): {}; within {}% on the total: {}; transcripts larger by more than {}%: {}. \
         Not compared, with no message inside the window: {}.\n",
        agreement.sessions,
        agreement.tolerance_percent,
        agreement.within,
        agreement.tolerance_percent,
        agreement.exceeding,
        agreement.excluded
    );
    if agreement.sessions == 0 {
        return;
    }
    let total: &Comparison = &agreement.total;
    let mut table = Table::new(&[
        ("all sessions", false),
        ("input", true),
        ("cache write", true),
        ("cache read", true),
        ("output", true),
        ("total", true),
    ]);
    table.row(check_cells("transcripts", &total.transcripts));
    table.row(check_cells("provider", &total.provider));
    let (ours, theirs) = (&total.transcripts, &total.provider);
    table.row(vec![
        "difference".to_owned(),
        difference(ours.input, theirs.input),
        difference(ours.cache_write, theirs.cache_write),
        difference(ours.cache_read, theirs.cache_read),
        difference(ours.output, theirs.output),
        difference(ours.total, theirs.total),
    ]);
    table.render(out);

    let undercount = &total.undercount;
    let _ = writeln!(
        out,
        "Signed difference, transcripts less provider: {} tokens. The provider's excess is the \
         known undercount of the transcript method, calls its transcripts never hold: {} on \
         models no transcript holds, {} on the other models.\n",
        signed(total.difference),
        undercount.absent_models,
        signed(undercount.shared_models)
    );
    if !agreement.absent_models.is_empty() {
        let mut table = Table::new(&[
            ("model absent from the transcripts", false),
            ("sessions", true),
            ("provider total", true),
        ]);
        for model in &agreement.absent_models {
            table.row(vec![
                model.model.clone(),
                model.sessions.to_string(),
                model.total.to_string(),
            ]);
        }
        table.render(out);
    }

    let mut table = Table::new(&[
        ("session", false),
        ("windows", true),
        ("messages", true),
        ("transcripts", true),
        ("provider", true),
        ("difference", true),
        ("relative", true),
        ("absent models", true),
        ("other models", true),
        ("within", false),
    ]);
    for row in &agreement.rows {
        let c = &row.comparison;
        let within = if c.exceeds {
            "no, transcripts larger"
        } else if c.within {
            "yes"
        } else {
            "no"
        };
        table.row(vec![
            row.session.clone(),
            row.windows.to_string(),
            row.messages.to_string(),
            c.transcripts.total.to_string(),
            c.provider.total.to_string(),
            signed(c.difference),
            difference(c.transcripts.total, c.provider.total),
            c.undercount.absent_models.to_string(),
            signed(c.undercount.shared_models),
            within.to_owned(),
        ]);
    }
    table.render(out);
}

fn unpriced(report: &Report, out: &mut String) {
    if report.unpriced.is_empty() {
        return;
    }
    out.push_str("## Unpriced\n\n");
    out.push_str(
        "Models with no price at the time of some messages: their tokens are counted, their \
         cost and eqv are not.\n\n",
    );
    let mut table = Table::new(&[("model", false), ("messages", true)]);
    for model in &report.unpriced {
        table.row(vec![model.model.clone(), model.messages.to_string()]);
    }
    table.render(out);
}

/// Says how many rows of `total` were left out after the first [`LIMIT`].
fn more(total: usize, out: &mut String) {
    if total > LIMIT {
        let _ = writeln!(
            out,
            "{} more rows are in the JSON (`--format json`).\n",
            total - LIMIT
        );
    }
}

fn context(report: &Report, out: &mut String) {
    let curve = &report.context;
    out.push_str("## Context curve\n\n");
    let _ = writeln!(
        out,
        "Prompt size (input plus cache reads and writes) per context window; a compaction is a \
         drop of it between consecutive messages. Windows: {}; compactions: {}.\n",
        curve.windows, curve.compactions
    );
    if curve.rows.is_empty() {
        return;
    }
    let mut rows: Vec<_> = curve.rows.iter().collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.peak));
    let mut table = Table::new(&[
        ("session", false),
        ("agent", false),
        ("messages", true),
        ("start", true),
        ("peak", true),
        ("compactions", true),
    ]);
    for row in rows.iter().take(LIMIT) {
        table.row(vec![
            row.session.clone(),
            row.agent.clone().unwrap_or_default(),
            row.messages.to_string(),
            row.start.to_string(),
            row.peak.to_string(),
            row.compactions.to_string(),
        ]);
    }
    table.render(out);
    more(rows.len(), out);
}

/// One identity's estimates, apart from the exact sections.
pub(crate) fn estimates(estimates: &Estimates, out: &mut String) {
    out.push_str("---\n\n## Estimates\n\n");
    let _ = writeln!(
        out,
        "Every number below is an estimate and is never added to the exact figures above. \
         Each prices tool results (bytes_per_token = {}): {}.\n",
        estimates.bytes_per_token, estimates.formula
    );
    out.push_str("Known gaps:\n\n");
    for gap in &estimates.known_gaps {
        let _ = writeln!(out, "- {gap}");
    }
    out.push('\n');
    by_tool(estimates, out);
    by_file(estimates, out);
    repeated_reads(estimates, out);
    finding(estimates, out);
    items::inferred(&estimates.items, out);
}

const RESULT_COLUMNS: [(&str, bool); 5] = [
    ("calls", true),
    ("est. tokens", true),
    ("carry turns", true),
    ("est. eqv", true),
    ("of it carry", true),
];

fn result_cells(results: &ResultCost) -> Vec<String> {
    vec![
        results.calls.to_string(),
        results.tokens.to_string(),
        results.carry_turns.to_string(),
        eqv(results.eqv),
        eqv(results.carry_eqv),
    ]
}

fn by_tool(estimates: &Estimates, out: &mut String) {
    let section = &estimates.by_tool;
    out.push_str("### Cost by tool (estimate)\n\n");
    let mut columns = vec![("tool", false), ("errors", true)];
    columns.extend(RESULT_COLUMNS);
    let mut table = Table::new(&columns);
    for row in &section.rows {
        let mut cells = vec![row.name.clone(), row.errors.to_string()];
        cells.extend(result_cells(&row.results));
        table.row(cells);
    }
    let errors: u64 = section.rows.iter().map(|r| r.errors).sum();
    let mut cells = vec!["all tools".to_owned(), errors.to_string()];
    cells.extend(result_cells(&section.total));
    table.row(cells);
    table.render(out);
}

fn by_file(estimates: &Estimates, out: &mut String) {
    let section = &estimates.by_file;
    out.push_str("### Cost by file (estimate)\n\n");
    if section.rows.is_empty() {
        out.push_str("No file was touched.\n\n");
        return;
    }
    let mut columns = vec![
        ("repository", false),
        ("path", false),
        ("reads", true),
        ("searches", true),
        ("writes", true),
        ("execs", true),
        ("unknown", true),
        ("sessions", true),
    ];
    columns.extend(RESULT_COLUMNS);
    let mut table = Table::new(&columns);
    for row in section.rows.iter().take(LIMIT) {
        let mut cells = vec![
            repo(row.repo.as_ref()),
            row.path.clone(),
            row.reads.to_string(),
            row.searches.to_string(),
            row.writes.to_string(),
            row.execs.to_string(),
            row.unknowns.to_string(),
            row.sessions.to_string(),
        ];
        cells.extend(result_cells(&row.results));
        table.row(cells);
    }
    table.render(out);
    more(section.rows.len(), out);
}

fn repeated_reads(estimates: &Estimates, out: &mut String) {
    let section = &estimates.repeated_reads;
    out.push_str("### Repeated reads (estimate)\n\n");
    let _ = writeln!(
        out,
        "Within a session: {} reads, {} est. eqv. Across sessions: {} reads, {} est. eqv.\n",
        section.within.calls,
        eqv(section.within.eqv),
        section.across.calls,
        eqv(section.across.eqv)
    );
    if section.rows.is_empty() {
        return;
    }
    let mut table = Table::new(&[
        ("repository", false),
        ("path", false),
        ("reads", true),
        ("sessions", true),
        ("repeats within", true),
        ("est. eqv within", true),
        ("repeats across", true),
        ("est. eqv across", true),
    ]);
    for row in section.rows.iter().take(LIMIT) {
        table.row(vec![
            repo(row.repo.as_ref()),
            row.path.clone(),
            row.reads.to_string(),
            row.sessions.to_string(),
            row.within.calls.to_string(),
            eqv(row.within.eqv),
            row.across.calls.to_string(),
            eqv(row.across.eqv),
        ]);
    }
    table.render(out);
    more(section.rows.len(), out);
}

fn finding(estimates: &Estimates, out: &mut String) {
    let section = &estimates.finding;
    out.push_str("### Cost of finding (estimate)\n\n");
    let _ = writeln!(
        out,
        "Reads and searches before a session's first write: {} sessions, {} calls, {} est. \
         eqv. Sessions that wrote nothing: {}, {} calls, {} est. eqv.\n",
        section.sessions_with_write,
        section.before_write.calls,
        eqv(section.before_write.eqv),
        section.sessions_without_write,
        section.without_write.calls,
        eqv(section.without_write.eqv)
    );
    if section.rows.is_empty() {
        return;
    }
    let mut rows: Vec<_> = section.rows.iter().collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.results.cost.0));
    let mut columns = vec![("session", false), ("first write", false)];
    columns.extend(RESULT_COLUMNS);
    let mut table = Table::new(&columns);
    for row in rows.iter().take(LIMIT) {
        let mut cells = vec![
            row.session.clone(),
            row.first_write_ms
                .map_or_else(|| "none".to_owned(), time::format),
        ];
        cells.extend(result_cells(&row.results));
        table.row(cells);
    }
    table.render(out);
    more(rows.len(), out);
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn golden(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
    }

    /// The Markdown snapshot of the golden report of `bosun-heat` (the results of
    /// `report.exact` and `report.estimates` over the synthetic corpus). Run with
    /// `BOSUN_BLESS=1` to rewrite it.
    #[test]
    fn the_golden_report_renders_as_the_snapshot() {
        snapshot("report.json", "estimates.json", "tests/golden/report.md");
    }

    /// The same for the golden report of the seeded loop store of `bosun-heat` (#72): items,
    /// attempts, commits of the runs and the inferred sessions.
    #[test]
    fn the_golden_items_report_renders_as_the_snapshot() {
        snapshot(
            "items-report.json",
            "items-estimates.json",
            "tests/golden/report-items.md",
        );
    }

    fn snapshot(exact: &str, estimates: &str, markdown: &str) {
        let read = |name: &str| {
            std::fs::read_to_string(golden(&format!("../bosun-heat/tests/golden/{name}"))).unwrap()
        };
        let data = Document {
            exact: serde_json::from_str(&read(exact)).unwrap(),
            estimates: serde_json::from_str(&read(estimates)).unwrap(),
        };
        let mut text = String::new();
        document(&data, &mut text);
        check_snapshot(&text, markdown);
    }

    fn check_snapshot(text: &str, markdown: &str) {
        let snapshot = golden(markdown);
        if std::env::var_os("BOSUN_BLESS").is_some() {
            std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
            std::fs::write(&snapshot, text).unwrap();
        }
        let expected = std::fs::read_to_string(&snapshot)
            .unwrap()
            .replace("\r\n", "\n");
        assert!(
            text == expected,
            "the Markdown differs from {}; rerun with BOSUN_BLESS=1 and review the diff:\n{text}",
            snapshot.display()
        );
    }

    /// #8: the waits for two resources, longest first, with their counts and waits, and two
    /// worktrees with their sizes, the quarantined one's blocking file and the total; a report
    /// with neither prints neither heading. `mutant_report_drop_lease_waits` drops the waits.
    #[test]
    fn the_report_has_lease_waits_and_worktree_disk_use() {
        let read = std::fs::read_to_string(golden("../bosun-heat/tests/golden/report.json"));
        let mut report: Report = serde_json::from_str(&read.unwrap()).unwrap();
        report.items.lease_waits.clear();
        report.items.worktrees.clear();
        let mut text = String::new();
        super::report(&report, &mut text);
        assert!(!text.contains("## Lease waits"), "{text}");
        assert!(!text.contains("## Worktree disk use"), "{text}");

        report.items.lease_waits = vec![
            bosun_api::LeaseWaits {
                resource: "rig".to_owned(),
                requests: 3,
                total_ms: 95_400,
                longest_ms: 61_250,
            },
            bosun_api::LeaseWaits {
                resource: "cache/alpha".to_owned(),
                requests: 1,
                total_ms: 800,
                longest_ms: 800,
            },
        ];
        report.items.worktrees = vec![
            bosun_api::WorktreeUse {
                item: "alpha#3".to_owned(),
                path: "/work/worktrees/alpha-3".to_owned(),
                kind: "item".to_owned(),
                state: "created".to_owned(),
                bytes: Some(3 * 1024 * 1024),
                blocking: None,
            },
            bosun_api::WorktreeUse {
                item: "alpha#2".to_owned(),
                path: "/work/worktrees/alpha-2".to_owned(),
                kind: "verdict".to_owned(),
                state: "quarantined".to_owned(),
                bytes: Some(512 * 1024),
                blocking: Some("target/lock".to_owned()),
            },
        ];
        let mut text = String::new();
        super::report(&report, &mut text);
        let waits = text
            .split("## Lease waits\n\n")
            .nth(1)
            .unwrap_or_else(|| panic!("no lease waits:\n{text}"));
        let rig = waits.find("| rig | 3 | 95.4 s | 61.2 s |");
        let cache = waits.find("| cache/alpha | 1 | 0.8 s | 0.8 s |");
        assert!(
            rig.is_some() && cache.is_some() && rig < cache,
            "the waits, longest first:\n{waits}"
        );
        let disk = text
            .split("## Worktree disk use\n\n")
            .nth(1)
            .unwrap_or_else(|| panic!("no worktree disk use:\n{text}"));
        for row in [
            "| alpha#3 | item | created | 3.0 MiB | /work/worktrees/alpha-3 |",
            "| alpha#2 | verdict | quarantined (blocked by target/lock) | 512.0 KiB | \
             /work/worktrees/alpha-2 |",
            "| total of 2 |  |  | 3.5 MiB |  |",
        ] {
            assert!(disk.contains(row), "{row}\n{disk}");
        }
        assert!(
            text.find("## Lease waits") > text.find("### Commits of the runs"),
            "after the existing sections"
        );
    }

    /// #7: the refused tool calls of the range, one row per tool and target with its count and
    /// items, after the existing sections; a report with none prints no heading.
    /// `mutant_report_drop_denied_calls` drops the section.
    #[test]
    fn the_report_lists_denied_tool_calls() {
        let read = std::fs::read_to_string(golden("../bosun-heat/tests/golden/report.json"));
        let mut report: Report = serde_json::from_str(&read.unwrap()).unwrap();
        report.items.denied_calls.clear();
        let mut text = String::new();
        super::report(&report, &mut text);
        assert!(!text.contains("## Denied tool calls"), "{text}");

        report.items.denied_calls = vec![
            bosun_api::DeniedCall {
                tool: "Bash".to_owned(),
                target: Some("git push origin HEAD".to_owned()),
                count: 3,
                items: vec!["alpha#2".to_owned(), "alpha#3".to_owned()],
            },
            bosun_api::DeniedCall {
                tool: "WebFetch".to_owned(),
                target: Some("https://example.invalid/docs".to_owned()),
                count: 1,
                items: vec!["alpha#3".to_owned()],
            },
        ];
        let mut text = String::new();
        super::report(&report, &mut text);
        let section = text
            .split("## Denied tool calls\n\n")
            .nth(1)
            .unwrap_or_else(|| panic!("no denied tool calls:\n{text}"));
        let push = section.find("| Bash | git push origin HEAD | 3 | alpha#2, alpha#3 |");
        let fetch = section.find("| WebFetch | https://example.invalid/docs | 1 | alpha#3 |");
        assert!(
            push.is_some() && fetch.is_some() && push < fetch,
            "both rows, most frequent first:\n{section}"
        );
        assert!(
            text.find("## Denied tool calls") > text.find("### Commits of the runs"),
            "after the existing sections"
        );
    }

    /// The Markdown snapshot of the golden heat metrics of `bosun-heat` (the result of
    /// `heat.metrics` over the synthetic corpus); `BOSUN_BLESS=1` rewrites it. Besides the
    /// snapshot, the labels are held by hand. `mutant_heat_metrics_md_estimate_unlabelled`
    /// prints `exact` on every row.
    #[test]
    fn the_golden_heat_metrics_render_as_the_snapshot() {
        let read = std::fs::read_to_string(golden("../bosun-heat/tests/golden/heat-metrics.json"));
        let metrics: bosun_api::HeatMetrics = serde_json::from_str(&read.unwrap()).unwrap();
        let mut text = String::new();
        heat::heat_metrics(&metrics, &mut text);

        assert!(
            text.starts_with("# bosun heat metrics: personal\n"),
            "{text}"
        );
        let rows: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("| alpha |"))
            .collect();
        assert_eq!(
            rows.len(),
            metrics.metrics.len(),
            "one row per metric:\n{text}"
        );
        let findings = rows
            .iter()
            .filter(|r| r.contains("| finding_tokens_per_session |"))
            .count();
        assert_eq!(findings, 2, "{text}");
        for row in &rows {
            if row.contains("| finding_tokens_per_session |") {
                assert!(
                    row.contains("| estimate (bytes_per_token = 4) |"),
                    "an estimate says so: {row}"
                );
                assert!(!row.contains("| exact |"), "{row}");
            } else {
                assert!(
                    !row.contains("estimate"),
                    "no other row is an estimate: {row}"
                );
                assert!(row.contains("| exact |"), "every other row is exact: {row}");
            }
        }
        // `tool_error_rate` of the `run` kind: value 100000 ppm = 100000 / 1_000_000 = 0.1,
        // which is 10.0% (1 error call over 10 calls).
        assert!(
            rows.contains(
                &"| alpha | claude | run | tool_error_rate | 10.0% | ppm | 1 | 10 call | exact | \
                  yes |"
            ),
            "{text}"
        );

        check_snapshot(&text, "tests/golden/heat-metrics.md");
    }

    fn empty_reflection() -> bosun_api::Reflect {
        bosun_api::Reflect {
            identity: "work".to_owned(),
            from_ms: 1_000_000_000_000,
            to_ms: 1_000_086_400_000,
            repo: None,
            groups: Vec::new(),
            delivery: None,
            delivery_buckets: None,
            delivery_groups: Vec::new(),
        }
    }

    fn reflection_group() -> bosun_api::ReflectGroup {
        bosun_api::ReflectGroup {
            repo: RepoRef {
                name: Some("alpha".to_owned()),
                path: "/fixture/alpha".to_owned(),
            },
            provider: "synthetic".to_owned(),
            items: 1,
            attempts: 1,
            timed_attempts: 1,
            wall_ms: 6_000,
            parked_ms: 0,
            other_ms: 0,
            steps: Vec::new(),
            session: None,
            session_reason: Some("The provider stores no session timing.".to_owned()),
            tool_gaps: None,
            tokens: None,
            slowest: Vec::new(),
        }
    }

    /// The synthetic reflection from `bosun-heat`. Run with `BOSUN_BLESS=1` to rewrite it.
    #[test]
    fn the_golden_reflection_renders_as_the_snapshot() {
        let read = std::fs::read_to_string(golden("../bosun-heat/tests/golden/reflect.json"));
        let data = serde_json::from_str(&read.unwrap()).unwrap();
        let mut text = String::new();
        reflect::reflection(&data, &mut text);
        check_snapshot(&text, "tests/golden/reflect.md");
    }

    #[test]
    fn a_reflection_keeps_the_steps_in_the_ranked_order() {
        let mut group = reflection_group();
        group.steps = [
            ("verdict", 3_000, 500_000),
            ("claim", 2_000, 333_333),
            ("session", 1_000, 166_666),
        ]
        .into_iter()
        .map(|(step, ms, share_ppm)| bosun_api::ReflectStep {
            step: step.to_owned(),
            nested: false,
            attempts: 1,
            spans: 1,
            total_ms: ms,
            share_ppm: Some(share_ppm),
            median_ms: ms,
            p90_ms: ms,
            max_ms: ms,
            item: "local:demo#1".to_owned(),
            attempt: 1,
            git: 0,
        })
        .collect();
        let mut data = empty_reflection();
        data.groups.push(group);
        let mut text = String::new();
        reflect::reflection(&data, &mut text);
        let (_, time) = text.split_once("**Where the time went**").unwrap();
        let (time, _) = time.split_once("**Inside the sessions**").unwrap();
        let names: Vec<_> = time
            .lines()
            .filter_map(|line| line.strip_prefix('|'))
            .skip(2)
            .map(|row| row.split('|').next().unwrap().trim())
            .collect();
        assert_eq!(names, ["verdict", "claim", "session", "other"], "{text}");
    }

    #[test]
    fn uncounted_tokens_print_as_not_counted_never_as_zero() {
        let mut group = reflection_group();
        group.slowest.push(bosun_api::ReflectAttempt {
            item: "local:<demo|fixture>#1".to_owned(),
            attempt: 1,
            wall_ms: 6_000,
            session_ms: 5_000,
            verdict_ms: 1_000,
            eqv: None,
        });
        let mut data = empty_reflection();
        data.groups.push(group);
        let mut text = String::new();
        reflect::reflection(&data, &mut text);
        let (_, tokens) = text.split_once("**Where the tokens went**").unwrap();
        let (tokens, _) = tokens.split_once("**Slowest attempts**").unwrap();
        assert_eq!(
            tokens.trim(),
            "not counted: this provider's transcripts are not read",
            "{text}"
        );
        assert!(
            text.contains(
                r"| local:&lt;demo\|fixture&gt;#1 | 1 | 0:00:06 | 0:00:05 | 0:00:01 |  |"
            ),
            "{text}"
        );
        assert!(
            text.contains("The provider stores no session timing."),
            "{text}"
        );
    }

    #[test]
    fn a_reflection_of_an_empty_range_says_so() {
        let mut text = String::new();
        reflect::reflection(&empty_reflection(), &mut text);
        assert!(text.starts_with("# bosun reflect: work\n"), "{text}");
        assert!(
            text.ends_with("\nNo attempt of a run in this range.\n"),
            "{text}"
        );
        assert!(!text.lines().any(|line| line.starts_with('|')), "{text}");
    }

    /// A range with no metric says so in one line and prints no table.
    #[test]
    fn heat_metrics_of_an_empty_range_say_so() {
        let metrics = bosun_api::HeatMetrics {
            identity: "work".to_owned(),
            from_ms: 1_000_000_000_000,
            to_ms: 1_000_086_400_000,
            repo: None,
            bytes_per_token: 4,
            metrics: Vec::new(),
        };
        let mut text = String::new();
        heat::heat_metrics(&metrics, &mut text);
        assert!(text.starts_with("# bosun heat metrics: work\n"), "{text}");
        assert!(
            text.contains("Nothing in the range: no metric has a sample.\n"),
            "{text}"
        );
        assert!(
            !text.lines().any(|l| l.starts_with('|')),
            "no table:\n{text}"
        );
    }

    /// A synthetic proposal of `heat.list`.
    fn proposal(key: &str, detector: &str, subject: &str) -> bosun_api::ProposalView {
        bosun_api::ProposalView {
            key: key.to_owned(),
            repo: RepoRef {
                name: Some("alpha".to_owned()),
                path: "/synthetic/alpha".to_owned(),
            },
            provider: "claude".to_owned(),
            detector: detector.to_owned(),
            detector_version: 1,
            remedy: "index_or_split".to_owned(),
            subject_kind: "file".to_owned(),
            subject: subject.to_owned(),
            metric: "file_read_sessions".to_owned(),
            unit: "sessions".to_owned(),
            estimate: false,
            baseline_value: 91,
            threshold: 53,
            target_value: 27,
            // 2026-11-01 and 2026-11-15, UTC.
            window_from_ms: 1_793_491_200_000,
            window_to_ms: 1_793_491_200_000 + 14 * 86_400_000,
            sample: 112,
            impact_eqv_estimate: Some(1_300_000),
            state: "open".to_owned(),
            created_ms: 1_793_491_200_000,
            last_seen_ms: 1_793_491_200_000,
            seen_count: 2,
            dismiss_reason: None,
            landed_how: None,
            landed_sha: None,
            landed_ms: None,
            followup_due_ms: None,
            item: None,
            after_value: None,
            after_scaled: None,
            after_sample: None,
            outcome: None,
            measured_ms: None,
            guard_metric: None,
            guard_baseline: None,
            guard_after: None,
            drift: None,
            confounder: None,
            evidence: Vec::new(),
        }
    }

    /// The cells of the Markdown table in `text`: its header, then its body rows.
    fn table_of(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
        let mut lines = text.lines().filter(|l| l.starts_with('|'));
        let cells = |line: &str| -> Vec<String> {
            let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
            inner.split('|').map(|c| c.trim().to_owned()).collect()
        };
        let header = cells(lines.next().expect("a table"));
        let _alignment = lines.next();
        (header, lines.map(cells).collect())
    }

    /// #11 D: each proposal's row holds its metric and unit, its current value, threshold,
    /// target, window and sample, and the impact under a header saying it is an estimate,
    /// empty when there is none; three evidence lines follow. No proposal is one line and no
    /// table (`mutant_heat_list_drops_target` leaves the target out).
    #[test]
    fn bosun_heat_lists_metric_value_target_and_window() {
        let mut d1 = proposal("0123456789abcdef", "file_read_across_runs", "src/big.rs");
        d1.evidence = (1..=5).map(|n| format!("synthetic evidence {n}")).collect();
        let mut d3 = proposal(
            "fedcba9876543210",
            "unchanged_file_read_bytes",
            "src/other.rs",
        );
        d3.metric = "unchanged_file_read_bytes_per_item".to_owned();
        d3.unit = "bytes_per_closed_item".to_owned();
        d3.baseline_value = 48_000;
        d3.threshold = 16_000;
        d3.target_value = 8_000;
        d3.sample = 6;
        d3.impact_eqv_estimate = None;
        let list = bosun_api::HeatProposals {
            identity: "work".to_owned(),
            proposals: vec![d1, d3],
            detectors: Vec::new(),
            waiting: 0,
            evaluations: Vec::new(),
        };
        let mut text = String::new();
        heat::heat_proposals(&list, false, &mut text);
        assert!(text.starts_with("# bosun heat: work\n"), "{text}");
        let (header, rows) = table_of(&text);
        assert_eq!(rows.len(), 2, "{text}");
        let column = |name: &str| {
            header
                .iter()
                .position(|h| h == name)
                .unwrap_or_else(|| panic!("no column {name:?}:\n{text}"))
        };
        let d1 = &rows[0];
        assert_eq!(d1[column("key")], "0123456789abcdef", "{text}");
        assert_eq!(d1[column("subject")], "src/big.rs", "{text}");
        assert_eq!(d1[column("metric")], "file_read_sessions", "{text}");
        assert_eq!(d1[column("unit")], "sessions", "{text}");
        assert_eq!(d1[column("value")], "91", "{text}");
        assert_eq!(d1[column("threshold")], "53", "{text}");
        assert_eq!(d1[column("target")], "27", "{text}");
        assert_eq!(d1[column("sample")], "112", "{text}");
        assert_eq!(d1[column("window from")], "2026-11-01", "{text}");
        assert_eq!(d1[column("window to")], "2026-11-15", "{text}");
        assert_eq!(d1[column("state")], "open", "{text}");
        let impact = header
            .iter()
            .position(|h| h.contains("impact") && h.contains("estimate"))
            .unwrap_or_else(|| panic!("no impact estimate column:\n{text}"));
        assert_eq!(d1[impact], "1300000", "{text}");
        let d3 = &rows[1];
        assert_eq!(d3[column("target")], "8000", "{text}");
        assert_eq!(d3[impact], "", "{text}");
        for n in 1..=3 {
            assert!(
                text.contains(&format!("synthetic evidence {n}\n")),
                "{text}"
            );
        }
        for n in 4..=5 {
            assert!(!text.contains(&format!("synthetic evidence {n}")), "{text}");
        }

        let empty = bosun_api::HeatProposals {
            identity: "work".to_owned(),
            proposals: Vec::new(),
            detectors: Vec::new(),
            waiting: 0,
            evaluations: Vec::new(),
        };
        let mut text = String::new();
        heat::heat_proposals(&empty, false, &mut text);
        assert!(text.contains("No proposal.\n"), "{text}");
        assert!(
            !text.lines().any(|l| l.starts_with('|')),
            "no table:\n{text}"
        );
    }

    /// #11 D: a landed or measured proposal shows how and when it landed, its before (the
    /// value), its after (the scaled figure, marked so), its outcome, its guard's before and
    /// after and its drift; a flagged detector gets one `candidate for removal:` line under the
    /// table, and none is printed without a flag (`mutant_heat_list_drops_outcome` leaves the
    /// outcome column out).
    #[test]
    fn bosun_heat_shows_before_and_after_and_flags_a_detector() {
        // 2026-11-20, UTC.
        let landed_ms = 1_793_491_200_000 + 19 * 86_400_000;
        let mut moved = proposal("0123456789abcdef", "file_read_across_runs", "src/big.rs");
        moved.state = "measured".to_owned();
        moved.landed_how = Some("marker".to_owned());
        moved.landed_ms = Some(landed_ms);
        moved.followup_due_ms = Some(landed_ms + 14 * 86_400_000);
        moved.after_value = Some(36);
        moved.after_scaled = Some(12);
        moved.after_sample = Some(336);
        moved.outcome = Some("moved".to_owned());
        moved.measured_ms = moved.followup_due_ms;
        moved.guard_metric = Some("dir_read_bytes_per_closed_item".to_owned());
        moved.guard_baseline = Some(60_000);
        moved.guard_after = Some(20_000);
        moved.drift = Some(2);
        moved.confounder = Some("models before: m1; after: m2".to_owned());
        let mut not_moved = proposal("1111111111111111", "file_reread_in_session", "src/b.rs");
        not_moved.state = "measured".to_owned();
        not_moved.landed_how = Some("item".to_owned());
        not_moved.landed_ms = Some(landed_ms);
        not_moved.after_value = Some(90);
        not_moved.outcome = Some("not_moved".to_owned());
        let mut landed = proposal("2222222222222222", "file_read_across_runs", "src/c.rs");
        landed.state = "landed".to_owned();
        landed.landed_how = Some("manual".to_owned());
        landed.landed_ms = Some(landed_ms);
        let standing = |detector: &str, flagged: Option<&str>| bosun_api::DetectorStanding {
            detector: detector.to_owned(),
            measured: 6,
            improved: 1,
            dismissed: 2,
            accepted: 3,
            ignored: 1,
            pending: 0,
            acceptance_pct: Some(50),
            flagged: flagged.map(str::to_owned),
        };
        let mut list = bosun_api::HeatProposals {
            identity: "work".to_owned(),
            proposals: vec![moved, not_moved, landed],
            detectors: vec![
                standing("file_read_across_runs", Some("rarely_moves")),
                standing("file_reread_in_session", None),
            ],
            waiting: 0,
            evaluations: Vec::new(),
        };
        let mut text = String::new();
        heat::heat_proposals(&list, false, &mut text);
        let (header, rows) = table_of(&text);
        assert_eq!(rows.len(), 3, "{text}");
        let column = |name: &str| {
            header
                .iter()
                .position(|h| h == name)
                .unwrap_or_else(|| panic!("no column {name:?}:\n{text}"))
        };
        let outcomes: Vec<&str> = rows.iter().map(|r| r[column("outcome")].as_str()).collect();
        assert_eq!(outcomes, ["moved", "not_moved", ""], "{text}");
        let moved = &rows[0];
        assert_eq!(moved[column("value")], "91", "the before:\n{text}");
        let after = &moved[column("after")];
        assert!(
            after.starts_with("12") && after.contains("scaled"),
            "{after:?}:\n{text}"
        );
        assert_eq!(moved[column("landed")], "marker 2026-11-20", "{text}");
        assert_eq!(moved[column("guard before")], "60000", "{text}");
        assert_eq!(moved[column("guard after")], "20000", "{text}");
        assert_eq!(moved[column("drift")], "2", "{text}");
        assert_eq!(
            moved[column("confounder")],
            "models before: m1; after: m2",
            "{text}"
        );
        assert_eq!(rows[1][column("after")], "90", "unscaled:\n{text}");
        assert_eq!(rows[2][column("after")], "", "{text}");
        assert_eq!(rows[2][column("landed")], "manual 2026-11-20", "{text}");
        let flags: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("candidate for removal:"))
            .collect();
        assert_eq!(
            flags,
            ["candidate for removal: file_read_across_runs \
                 (rarely_moves: 1 of 6 measured moved, 2 dismissed)"],
            "{text}"
        );

        list.detectors = vec![standing("file_read_across_runs", None)];
        let mut text = String::new();
        heat::heat_proposals(&list, false, &mut text);
        assert!(!text.contains("candidate for removal:"), "{text}");
    }

    /// #265: one `acceptance:` line per detector, in the daemon's order, with its decisions and
    /// its rate (`n/a` when nothing was decided), under the table and under "No proposal.";
    /// none without a detector (`mutant_heat_list_drops_acceptance` prints none).
    #[test]
    fn bosun_heat_prints_the_acceptance_of_each_detector() {
        let standing = |detector: &str, (accepted, ignored, dismissed, pending), acceptance_pct| {
            bosun_api::DetectorStanding {
                detector: detector.to_owned(),
                measured: 0,
                improved: 0,
                dismissed,
                accepted,
                ignored,
                pending,
                acceptance_pct,
                flagged: None,
            }
        };
        let mut list = bosun_api::HeatProposals {
            identity: "work".to_owned(),
            proposals: vec![proposal(
                "0123456789abcdef",
                "file_read_across_runs",
                "src/big.rs",
            )],
            detectors: vec![
                standing("file_read_across_runs", (2, 1, 1, 3), Some(50)),
                standing("file_reread_in_session", (0, 0, 0, 2), None),
            ],
            waiting: 0,
            evaluations: Vec::new(),
        };
        let expected = [
            "acceptance: file_read_across_runs 50% (2 accepted, 1 ignored, 1 rejected, 3 pending)",
            "acceptance: file_reread_in_session n/a (0 accepted, 0 ignored, 0 rejected, 2 pending)",
        ];
        let lines = |list: &bosun_api::HeatProposals| {
            let mut text = String::new();
            heat::heat_proposals(list, false, &mut text);
            let lines: Vec<String> = text
                .lines()
                .filter(|l| l.starts_with("acceptance:"))
                .map(str::to_owned)
                .collect();
            (lines, text)
        };
        let (got, text) = lines(&list);
        assert_eq!(got, expected, "{text}");

        list.proposals.clear();
        let (got, text) = lines(&list);
        assert!(text.contains("No proposal."), "{text}");
        assert_eq!(got, expected, "{text}");

        list.detectors.clear();
        let (got, text) = lines(&list);
        assert!(got.is_empty(), "{text}");
    }

    /// A repository's stored last evaluation, at `at_ms` and failed with `error`.
    fn last(name: &str, at_ms: Option<i64>, error: Option<&str>) -> bosun_api::HeatLastEvaluation {
        bosun_api::HeatLastEvaluation {
            repo: RepoRef {
                name: Some(name.to_owned()),
                path: format!("/fixture/{name}"),
            },
            at_ms,
            tried_ms: at_ms.or(Some(0)),
            took_ms: None,
            error: error.map(str::to_owned),
        }
    }

    /// #249: under "No proposal." each repository says when it was last evaluated, or that it
    /// never was, and that its last try failed with its error; the sightings that wait are
    /// counted, and not once `--sightings` lists them (`mutant_cli_heat_hides_the_failed_evaluation`
    /// leaves the error out).
    #[test]
    fn waiting_sightings_and_a_failed_evaluation_are_said_under_an_empty_list() {
        // 2026-11-28T10:00:00Z.
        let at = 1_793_491_200_000 + 27 * 86_400_000 + 10 * 3_600_000;
        let list = bosun_api::HeatProposals {
            identity: "work".to_owned(),
            proposals: Vec::new(),
            detectors: Vec::new(),
            waiting: 6,
            evaluations: vec![
                last("alpha", Some(at), None),
                last("beta", Some(at), Some("the store is busy")),
                last("gamma", None, None),
            ],
        };
        let mut text = String::new();
        heat::heat_proposals(&list, false, &mut text);
        assert!(text.contains("No proposal.\n"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        let line = |prefix: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(prefix))
                .copied()
                .unwrap_or_else(|| panic!("no line {prefix:?}:\n{text}"))
        };
        let alpha = line("- alpha: ");
        assert!(alpha.contains("last evaluated 2026-11-28T10:00"), "{text}");
        assert!(!alpha.contains("failed"), "{text}");
        let beta = line("- beta: ");
        assert!(beta.contains("last evaluated 2026-11-28T10:00"), "{text}");
        assert!(
            beta.contains("the last try failed: the store is busy"),
            "{text}"
        );
        assert_eq!(line("- gamma: "), "- gamma: never evaluated", "{text}");
        assert!(
            text.contains(
                "6 sightings wait for a second evaluation after a finished session \
                 (--sightings lists them).\n"
            ),
            "{text}"
        );

        let mut asked = String::new();
        heat::heat_proposals(&list, true, &mut asked);
        assert!(!asked.contains("sightings wait"), "{asked}");
        assert!(asked.contains("the last try failed"), "{asked}");
    }

    /// #249: `heat evaluate` prints one row per repository with each count, whether it was
    /// fresh and its error, then one line per silent detector.
    #[test]
    fn an_evaluation_is_rendered_with_its_counts_and_its_error() {
        let mut beta = crate::heat::tests::repo_evaluation("beta", Some("the store is busy"));
        beta.fresh = false;
        let mut alpha = crate::heat::tests::repo_evaluation("alpha", None);
        alpha.insufficient = vec![bosun_api::HeatInsufficient {
            detector: "slow_verdict".to_owned(),
            provider: "claude".to_owned(),
            closed_items: 1,
            run_sessions: 2,
            reason: None,
        }];
        let evaluation = bosun_api::HeatEvaluation {
            identity: "work".to_owned(),
            at_ms: 1_793_491_200_000,
            repos: vec![alpha, beta],
        };
        let mut text = String::new();
        heat::heat_evaluation(&evaluation, &mut text);
        assert!(text.starts_with("# bosun heat evaluate: work\n"), "{text}");
        let (header, rows) = table_of(&text);
        assert_eq!(rows.len(), 2, "{text}");
        let column = |name: &str| {
            header
                .iter()
                .position(|h| h == name)
                .unwrap_or_else(|| panic!("no column {name:?}:\n{text}"))
        };
        let alpha = &rows[0];
        for (name, value) in [
            ("repository", "alpha"),
            ("findings", "4"),
            ("new sightings", "2"),
            ("promoted", "1"),
            ("held back", "3"),
            ("waiting", "5"),
            ("seen", "6"),
            ("forgotten", "7"),
            ("expired", "8"),
            ("landed", "9"),
            ("measured", "10"),
            ("fresh", "yes"),
            ("error", ""),
        ] {
            assert_eq!(alpha[column(name)], value, "{name}:\n{text}");
        }
        assert_eq!(rows[1][column("fresh")], "no", "{text}");
        assert_eq!(rows[1][column("error")], "the store is busy", "{text}");
        let silent: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("- insufficient:"))
            .collect();
        assert_eq!(
            silent,
            ["- insufficient: slow_verdict (claude) in alpha: 1 closed items, 2 run sessions"],
            "{text}"
        );
    }

    #[test]
    fn cells_escape_the_column_separator_and_tags() {
        let mut table = Table::new(&[("a", false)]);
        table.row(vec!["x|y <b>".to_owned()]);
        let mut out = String::new();
        table.render(&mut out);
        assert_eq!(out, "| a |\n| --- |\n| x\\|y &lt;b&gt; |\n\n");
    }
}
