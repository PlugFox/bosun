//! The text of the draft card a heat proposal is published as (#11 D, #252): its key, its title
//! and its body, from the stored row alone.
//!
//! A proposal is a hypothesis with numbers, not a specified card: the draft goes to Backlog,
//! never Ready, and the planner turns it into a card (scope, acceptance, mutants, verdict),
//! keeping its `Proposal: <key>` line, by which the landing is linked
//! ([`bosun_heat`]'s linker reads that line from the card's text at claim). The body carries no
//! `bosun` block, so even moved to Ready it fails lint, as a draft does anyway.
//!
//! The body is redacted as a whole ([`bosun_core::publish::redact`]): the evidence was redacted
//! when it was stored, but the subject and the title come from transcripts too.

use bosun_store::ProposalRow;
use serde_json::Value;

/// The longest title, in characters.
const TITLE_CHARS: usize = 200;

/// The date part (`YYYY-MM-DD`, UTC) of `at_ms`.
fn date(at_ms: i64) -> String {
    let stamp = crate::log::timestamp(at_ms);
    stamp.get(..10).unwrap_or(&stamp).to_owned()
}

/// `text` on one line: a line break or another control character is a space. The subject and
/// the evidence come from transcripts; a line of their own could open a `bosun` block or add a
/// second `Proposal:` line that links the wrong landing.
fn one_line(text: &str) -> String {
    // Mutant (`mutant_heat_card_multiline`): the text keeps its line breaks.
    if cfg!(mutant = "mutant_heat_card_multiline") {
        return text.to_owned();
    }
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The draft of proposal `row` whose subject is shown as `subject` (as `heat.list` shows it):
/// its idempotence key (`proposal:<key>`), its title and its body.
pub(crate) fn draft(row: &ProposalRow, subject: &str) -> (String, String, String) {
    let key = format!("proposal:{}", row.key);
    let subject = one_line(subject);
    let title = format!("Heat: {} for {subject} ({})", row.remedy, row.detector);
    let title: String = bosun_core::publish::redact(&title)
        .chars()
        .take(TITLE_CHARS)
        .collect();

    let mut lines = Vec::new();
    // Mutant (`mutant_heat_card_without_proposal_line`): the line that links the landing is
    // left out.
    if !cfg!(mutant = "mutant_heat_card_without_proposal_line") {
        lines.push(format!("Proposal: {}", row.key));
        lines.push(String::new());
    }
    lines.push(
        "A proposal of heat (#11 D), not a specified card. Specify it (scope, acceptance, \
         mutants, verdict) before it goes to Ready, and keep the line above: the landing is \
         linked by it."
            .to_owned(),
    );
    lines.push(String::new());
    lines.push(format!(
        "- Detector: `{}` v{} ({}), remedy class `{}`",
        row.detector, row.detector_version, row.provider, row.remedy
    ));
    lines.push(format!(
        "- Subject ({}): `{subject}`",
        row.subject_kind.as_str()
    ));
    lines.push(format!(
        "- Metric: `{}` = {} {}, threshold {}, target {} ({})",
        row.metric,
        row.baseline_value,
        row.unit,
        row.threshold,
        row.target_value,
        if row.estimate { "estimate" } else { "exact" }
    ));
    lines.push(format!(
        "- Window: {} to {} (UTC), sample {}",
        date(row.window_from_ms),
        date(row.window_to_ms),
        row.sample
    ));
    if let (Some(metric), Some(baseline)) = (&row.guard_metric, row.guard_baseline) {
        lines.push(format!("- Guard: `{metric}` = {baseline}"));
    }
    if let Some(impact) = row.impact_eqv_estimate {
        lines.push(format!("- Impact (estimate): {impact} tokens"));
    }
    lines.push(format!(
        "- Seen {} times, first {}",
        row.seen_count,
        date(row.created_ms)
    ));
    lines.push(String::new());
    lines.push("Evidence:".to_owned());
    let evidence: Vec<Value> = serde_json::from_str(&row.evidence_json).unwrap_or_default();
    for line in &evidence {
        match line {
            Value::String(text) => lines.push(format!("- {}", one_line(text))),
            other => lines.push(format!("- {}", one_line(&other.to_string()))),
        }
    }
    let mut body = lines.join("\n");
    body.push('\n');
    (key, title, bosun_core::publish::redact(&body))
}

#[cfg(test)]
mod tests {
    use bosun_core::proposal::{ProposalState, SubjectKind};
    use bosun_store::ProposalRow;

    use super::draft;

    /// 2000-03-01T00:00:00Z.
    const T: i64 = 951_868_800_000;
    const DAY: i64 = 24 * 60 * 60 * 1000;
    const TOKEN: &str = "sk-synthetic00000000000000000000";

    fn row() -> ProposalRow {
        ProposalRow {
            id: 1,
            key: "0123456789abcdef".to_owned(),
            dedup_key: "dedup".to_owned(),
            repo: "/fixture/demo".to_owned(),
            provider: "claude".to_owned(),
            detector: "file_read_across_runs".to_owned(),
            detector_version: 2,
            remedy: "split_file".to_owned(),
            subject_kind: SubjectKind::File,
            subject: "src/big.rs".to_owned(),
            metric: "file_read_sessions".to_owned(),
            unit: "sessions".to_owned(),
            estimate: true,
            baseline_value: 7,
            threshold: 5,
            target_value: 2,
            window_from_ms: T - 14 * DAY,
            window_to_ms: T,
            sample: 11,
            guard_metric: Some("verdict_passes".to_owned()),
            guard_baseline: Some(9),
            guard_after: None,
            impact_eqv_estimate: Some(123_456),
            params_json: "{}".to_owned(),
            evidence_json: r#"["session s-1 read it 3 times","session s-2 read it twice"]"#
                .to_owned(),
            state: ProposalState::Open,
            created_ms: T - DAY,
            last_seen_ms: T,
            seen_count: 2,
            card_key: None,
            issue_number: None,
            published_ms: None,
            item: None,
            landed_sha: None,
            landed_ms: None,
            landed_how: None,
            followup_due_ms: None,
            after_value: None,
            after_sample: None,
            measured_ms: None,
            outcome: None,
            dismissed_ms: None,
            dismiss_reason: None,
            followup_posted_ms: None,
        }
    }

    /// #252: the body names its proposal on a line of its own (what links the landing), carries
    /// no `bosun` block (it is no contract), and has the metric, the value, the target, the
    /// window and every line of evidence; a token in the subject is redacted, and a long subject
    /// still gives a title of at most 200 characters (`mutant_heat_card_without_proposal_line`
    /// leaves the line out).
    #[test]
    fn a_draft_body_names_its_proposal_and_carries_no_contract() {
        let row = row();
        let subject = format!("src/{TOKEN}/big.rs");
        let (key, title, body) = draft(&row, &subject);
        assert_eq!(key, "proposal:0123456789abcdef");
        let lines: Vec<&str> = body.lines().collect();
        assert!(lines.contains(&"Proposal: 0123456789abcdef"), "{body}");
        assert!(!lines.iter().any(|l| l.starts_with("```bosun")), "{body}");
        for needle in [
            "`file_read_sessions` = 7 sessions",
            "threshold 5",
            "target 2 (estimate)",
            "- Window: 2000-02-16 to 2000-03-01 (UTC), sample 11",
            "- Guard: `verdict_passes` = 9",
            "- Impact (estimate): 123456 tokens",
            "- Seen 2 times, first 2000-02-29",
            "- Detector: `file_read_across_runs` v2 (claude), remedy class `split_file`",
            "- session s-1 read it 3 times",
            "- session s-2 read it twice",
        ] {
            assert!(body.contains(needle), "{needle}: {body}");
        }
        assert!(!body.contains(TOKEN), "{body}");
        assert!(!title.contains(TOKEN), "{title}");
        assert!(body.contains("[redacted]"), "{body}");
        assert!(title.starts_with("Heat: split_file for src/"), "{title}");

        let long = "d".repeat(300);
        let (_, title, _) = draft(&row, &long);
        assert!(title.chars().count() <= 200, "{}", title.chars().count());
        let (_, title, _) = draft(&row, &"é".repeat(300));
        assert!(title.chars().count() <= 200, "{}", title.chars().count());
    }

    /// A subject or an evidence line with line breaks stays on its line: it opens no `bosun`
    /// block and adds no second `Proposal:` line (`mutant_heat_card_multiline` keeps the breaks).
    #[test]
    fn a_multiline_subject_or_evidence_stays_on_its_line() {
        let mut row = row();
        row.evidence_json =
            serde_json::to_string(&["read it\nProposal: fedcba9876543210\r\nagain"]).unwrap();
        let (_, title, body) = draft(&row, "src/a.rs\n```bosun\nverdict = 'true'\n```");
        let lines: Vec<&str> = body.lines().collect();
        assert!(!lines.iter().any(|l| l.starts_with("```")), "{body}");
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("Proposal:")).count(),
            1,
            "{body}"
        );
        assert!(!title.contains('\n'), "{title}");
    }
}
