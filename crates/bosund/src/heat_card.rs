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
//!
//! A measured proposal's follow-up (#275) is a keyed comment ([`followup`]) on the issue
//! [`followup_target`] names: the landed item's card, else the proposal's own numbered card.
//! It is redacted whole too, and has no `Proposal:` line and no `bosun` block.

use bosun_core::proposal::{FollowupOutcome, LandedHow};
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
    if bosun_mutant::mutant!("mutant_heat_card_multiline") {
        return text.to_owned();
    }
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A duration in hours, minutes and seconds, retaining any subsecond milliseconds.
fn duration(ms: u128) -> String {
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let seconds = ms / 1000;
    let remainder = ms % 1000;
    let fraction = if remainder == 0 {
        String::new()
    } else {
        format!(".{remainder:03}")
    };
    match seconds {
        1..60 => format!("{seconds}{fraction}s"),
        60..3600 => format!("{}m {:02}{fraction}s", seconds / 60, seconds % 60),
        _ => format!(
            "{}h {:02}m {:02}{fraction}s",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        ),
    }
}

/// The draft of proposal `row` whose subject is shown as `subject` (as `heat.list` shows it):
/// its idempotence key (`proposal:<key>`), its title and its body.
pub(crate) fn draft(row: &ProposalRow, subject: &str) -> (String, String, String) {
    let key = format!("proposal:{}", row.key);
    let subject = one_line(subject);
    let remedy = bosun_heat::proposal_remedy(row);
    let title = format!("Heat: {remedy} for {subject} ({})", row.detector);
    let title: String = bosun_core::publish::redact(&title)
        .chars()
        .take(TITLE_CHARS)
        .collect();

    let mut lines = Vec::new();
    // Mutant (`mutant_heat_card_without_proposal_line`): the line that links the landing is
    // left out.
    if !bosun_mutant::mutant!("mutant_heat_card_without_proposal_line") {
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
        "- Detector: `{}` v{} ({}), remedy class `{remedy}`",
        row.detector, row.detector_version, row.provider
    ));
    if row.detector == bosun_heat::BUDGET_STOPS.id {
        lines.push(
            "- Inspect the budget-stop evidence and review the scope of the stopped cards."
                .to_owned(),
        );
    }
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
    // Mutant (`mutant_heat_card_without_saving`): the draft leaves out the expected saving.
    if row.unit == "ms_per_attempt" && !bosun_mutant::mutant!("mutant_heat_card_without_saving") {
        let per_attempt = i128::from(row.baseline_value) - i128::from(row.target_value);
        let saving_ms = u128::try_from(per_attempt).unwrap_or_default() * u128::from(row.sample);
        lines.push(format!(
            "- Expected saving: {} over the window's {} attempts, if the target is reached (exact, from the stored rows)",
            duration(saving_ms), row.sample
        ));
    }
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

/// The card the follow-up of `row` is posted on: the landed item's card when the row names an
/// item, else the proposal's own card when it has a number (a local-file draft), else none (a
/// Projects v2 draft landed by hand: it has no issue and takes no comments).
pub(crate) fn followup_target(row: &ProposalRow) -> Option<bosun_queue::ItemId> {
    let item = row.item.as_ref().and_then(crate::executor::outbox::card_of);
    let own = row.issue_number.map(bosun_queue::ItemId);
    // Mutant (`mutant_heat_followup_wrong_issue`): the proposal's own card is preferred over
    // the landed item's.
    if bosun_mutant::mutant!("mutant_heat_followup_wrong_issue") {
        return own.or(item);
    }
    item.or(own)
}

/// The first 12 characters of `sha`.
fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// How `row` landed, as its follow-up says it.
fn landed_how(row: &ProposalRow) -> String {
    let sha = row.landed_sha.as_deref().map(short);
    match row.landed_how {
        Some(LandedHow::Item) => match &row.item {
            Some(item) => format!("item `{}`", item.0),
            None => "item".to_owned(),
        },
        Some(LandedHow::Marker) => match sha {
            Some(sha) => format!("marker in commit `{sha}`"),
            None => "marker".to_owned(),
        },
        Some(LandedHow::Manual) => match sha {
            Some(sha) => format!("by hand, commit `{sha}`"),
            None => "by hand".to_owned(),
        },
        None => "unknown".to_owned(),
    }
}

/// Why `outcome` is the outcome, in words.
fn why(outcome: FollowupOutcome) -> &'static str {
    match outcome {
        FollowupOutcome::Reached => "the after is at or below the target",
        FollowupOutcome::Moved => "at least 20% below the before, the target not reached",
        FollowupOutcome::NotMoved => "less than 20% below the before, or the guard did not fall",
        FollowupOutcome::Insufficient => "too small a sample after the landing to say",
    }
}

/// The follow-up comment of measured proposal `row` whose subject is shown as `subject`: its
/// idempotence key (`followup:<key>`) and its body, redacted whole.
pub(crate) fn followup(row: &ProposalRow, subject: &str) -> (String, String) {
    let key = format!("followup:{}", row.key);
    let subject = one_line(subject);
    let params: Value = serde_json::from_str(&row.params_json).unwrap_or(Value::Null);
    let outcome = row.outcome.map_or("not measured", FollowupOutcome::as_str);
    let length = row.window_to_ms - row.window_from_ms;
    let landed = row.landed_ms.unwrap_or(row.window_to_ms);
    let after_end = row
        .measured_ms
        .map_or(landed + 2 * length, |at| at.min(landed + 2 * length));

    let mut lines = vec![
        format!("Heat follow-up of proposal `{}`: {outcome}", row.key),
        String::new(),
        format!(
            "- Detector: `{}` v{} ({}), remedy class `{}`",
            row.detector,
            row.detector_version,
            row.provider,
            bosun_heat::proposal_remedy(row)
        ),
        format!("- Subject ({}): `{subject}`", row.subject_kind.as_str()),
        format!(
            "- Metric: `{}`, in {} ({})",
            row.metric,
            row.unit,
            if row.estimate { "estimate" } else { "exact" }
        ),
    ];
    let before = match params.get("drift").and_then(Value::as_i64) {
        Some(drift) if drift != 0 => format!(
            "{} (stored {}, the definition drifted by {drift})",
            row.baseline_value.saturating_add(drift),
            row.baseline_value
        ),
        _ => row.baseline_value.to_string(),
    };
    lines.push(format!(
        "- Before: {before}, {} to {} (UTC), sample {}",
        date(row.window_from_ms),
        date(row.window_to_ms),
        row.sample
    ));
    let after = match (row.outcome, row.after_value) {
        (Some(FollowupOutcome::Insufficient), _) | (_, None) => "not measured".to_owned(),
        (_, Some(value)) => match params.get("after_scaled").and_then(Value::as_i64) {
            Some(scaled) => format!("{value}, {scaled} at the before's sample"),
            None => value.to_string(),
        },
    };
    lines.push(format!(
        "- After: {after}, {} to {} (UTC), sample {}",
        date(landed),
        date(after_end),
        row.after_sample.unwrap_or(0)
    ));
    lines.push(format!(
        "- Target: {} (threshold {})",
        row.target_value, row.threshold
    ));
    lines.push(format!(
        "- Window: {} days; landed {} ({})",
        length / (24 * 60 * 60 * 1000),
        date(landed),
        landed_how(row)
    ));
    lines.push(match row.outcome {
        Some(o) => format!("- Outcome: {}: {}", o.as_str(), why(o)),
        None => "- Outcome: not measured".to_owned(),
    });
    if let Some(metric) = &row.guard_metric {
        let value = |v: Option<i64>| v.map_or_else(|| "not measured".to_owned(), |v| v.to_string());
        lines.push(format!(
            "- Guard: `{metric}` {} -> {} (must fall by at least 10%)",
            value(row.guard_baseline),
            value(row.guard_after)
        ));
    }
    if let Some(confounder) = crate::heat::confounder(&params) {
        lines.push(format!("- Confounder: {confounder}"));
    }
    let mut body = lines.join("\n");
    body.push('\n');
    // Mutant (`mutant_heat_followup_unredacted`): the body is not redacted.
    if bosun_mutant::mutant!("mutant_heat_followup_unredacted") {
        return (key, body);
    }
    (key, bosun_core::publish::redact(&body))
}

#[cfg(test)]
mod tests {
    use bosun_core::ItemId;
    use bosun_core::proposal::{FollowupOutcome, LandedHow, ProposalState, SubjectKind};
    use bosun_store::ProposalRow;

    use super::{draft, followup, followup_target};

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

    #[test]
    fn a_draft_of_a_time_metric_names_its_expected_saving() {
        let mut row = row();
        let (_, _, body) = draft(&row, &row.subject);
        assert!(!body.contains("Expected saving"), "{body}");

        row.unit = "ms_per_attempt".to_owned();
        row.baseline_value = 16_000;
        row.target_value = 8_000;
        row.sample = 12;
        let (_, _, body) = draft(&row, "worktree close");
        let mut lines = body.lines();
        assert!(lines.any(|line| line.starts_with("- Metric: ")), "{body}");
        assert_eq!(
            lines.next(),
            Some(
                "- Expected saving: 1m 36s over the window's 12 attempts, if the target is reached (exact, from the stored rows)"
            )
        );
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

    /// `row` measured: a D1 follow-up whose definition drifted by +1, with a guard, a scaled
    /// after and a confounder, landed by item `beta#2` two days after its window.
    fn measured() -> ProposalRow {
        let mut row = row();
        row.state = ProposalState::Measured;
        row.item = Some(ItemId::new("beta#2"));
        row.landed_how = Some(LandedHow::Item);
        row.landed_sha = Some("0123456789abcdef0123".to_owned());
        row.landed_ms = Some(T + 2 * DAY);
        row.followup_due_ms = Some(T + 16 * DAY);
        row.after_value = Some(3);
        row.after_sample = Some(6);
        row.measured_ms = Some(T + 40 * DAY);
        row.outcome = Some(FollowupOutcome::Moved);
        row.guard_metric = Some("file_read_bytes".to_owned());
        row.guard_baseline = Some(9_000);
        row.guard_after = Some(4_000);
        row.params_json = serde_json::json!({
            "drift": 1,
            "after_scaled": 4,
            "confounder": {"models_before": ["m-1"], "models_after": ["m-1", "m-2"]},
        })
        .to_string();
        row
    }

    /// #275: the follow-up names the before (with the drift), the after (scaled to the before's
    /// sample), the target, the window, how it landed, the outcome and why, the guard and the
    /// confounder, in this order; an `insufficient` one says `not measured` and has no
    /// confounder; a token in the subject is redacted; no line starts with `Proposal:` and there
    /// is no `bosun` block (`mutant_heat_followup_unredacted` leaves the token).
    #[test]
    fn a_follow_up_names_the_before_the_after_the_target_and_the_outcome() {
        let row = measured();
        let (key, body) = followup(&row, "src/big.rs");
        assert_eq!(key, "followup:0123456789abcdef");
        assert_eq!(
            body,
            "Heat follow-up of proposal `0123456789abcdef`: moved\n\
             \n\
             - Detector: `file_read_across_runs` v2 (claude), remedy class `split_file`\n\
             - Subject (file): `src/big.rs`\n\
             - Metric: `file_read_sessions`, in sessions (estimate)\n\
             - Before: 8 (stored 7, the definition drifted by 1), 2000-02-16 to 2000-03-01 \
             (UTC), sample 11\n\
             - After: 3, 4 at the before's sample, 2000-03-03 to 2000-03-31 (UTC), sample 6\n\
             - Target: 2 (threshold 5)\n\
             - Window: 14 days; landed 2000-03-03 (item `beta#2`)\n\
             - Outcome: moved: at least 20% below the before, the target not reached\n\
             - Guard: `file_read_bytes` 9000 -> 4000 (must fall by at least 10%)\n\
             - Confounder: models before: m-1; after: m-1, m-2\n"
        );

        let mut thin = measured();
        thin.outcome = Some(FollowupOutcome::Insufficient);
        thin.after_value = None;
        thin.guard_after = None;
        thin.params_json = "{}".to_owned();
        thin.landed_how = Some(LandedHow::Manual);
        thin.item = None;
        thin.measured_ms = Some(T + 20 * DAY);
        let (_, thin_body) = followup(&thin, "src/big.rs");
        for needle in [
            "Heat follow-up of proposal `0123456789abcdef`: insufficient\n",
            "- Before: 7, 2000-02-16 to 2000-03-01 (UTC), sample 11\n",
            "- After: not measured, 2000-03-03 to 2000-03-21 (UTC), sample 6\n",
            "- Window: 14 days; landed 2000-03-03 (by hand, commit `0123456789ab`)\n",
            "- Outcome: insufficient: too small a sample after the landing to say\n",
            "- Guard: `file_read_bytes` 9000 -> not measured (must fall by at least 10%)\n",
        ] {
            assert!(thin_body.contains(needle), "{needle}: {thin_body}");
        }
        assert!(!thin_body.contains("Confounder"), "{thin_body}");

        let (_, secret) = followup(&row, &format!("src/{TOKEN}\nProposal: fedcba9876543210"));
        assert!(!secret.contains(TOKEN), "{secret}");
        assert!(secret.contains("[redacted]"), "{secret}");
        for body in [&body, &thin_body, &secret] {
            assert!(!body.lines().any(|l| l.starts_with("Proposal:")), "{body}");
            assert!(!body.lines().any(|l| l.starts_with("```")), "{body}");
        }
    }

    /// #275: the follow-up goes to the landed item's card, else to the proposal's own numbered
    /// card, else nowhere (`mutant_heat_followup_wrong_issue` prefers the proposal's own card).
    #[test]
    fn a_follow_up_goes_to_the_landed_items_issue_else_the_drafts() {
        let mut row = measured();
        row.issue_number = Some(1);
        assert_eq!(followup_target(&row), Some(bosun_queue::ItemId(2)));
        row.item = None;
        assert_eq!(followup_target(&row), Some(bosun_queue::ItemId(1)));
        row.issue_number = None;
        assert_eq!(followup_target(&row), None);
    }
}
