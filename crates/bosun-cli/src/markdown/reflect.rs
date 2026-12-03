//! `bosun reflect` as Markdown, one document per identity and one section per repository
//! and provider. Ranked rows follow the order of `reflect.get`.

use std::fmt::Write as _;

use bosun_api::{
    DeliveryCost, DeliveryProfile, FirstVerdicts, Reflect, ReflectAttempt, ReflectGroup,
    ReflectStep, ReflectTokens,
};

use super::{Table, repo};
use crate::time::{self, span};

/// A share rounded to a tenth of a percent.
fn percent(part: u64, whole: u64) -> String {
    let whole = u128::from(whole);
    let tenths = (u128::from(part) * 1000 + whole / 2)
        .checked_div(whole)
        .unwrap_or_default();
    format!("{}.{}%", tenths / 10, tenths % 10)
}

fn percent_ppm(ppm: u64) -> String {
    percent(ppm, 1_000_000)
}

/// Wrap a command subject in a code span. The table escapes it along with the other cells.
fn code_span(subject: &str) -> String {
    let subject = subject.replace(['\r', '\n'], " ");
    let longest = subject.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    if subject.starts_with('`')
        || subject.ends_with('`')
        || (subject.starts_with(' ')
            && subject.ends_with(' ')
            && !subject.trim_matches(' ').is_empty())
    {
        format!("{fence} {subject} {fence}")
    } else {
        format!("{fence}{subject}{fence}")
    }
}

/// The time and token breakdown of one identity's attempts in the range.
pub(crate) fn reflection(reflection: &Reflect, out: &mut String) {
    let _ = writeln!(out, "# bosun reflect: {}\n", reflection.identity);
    let _ = writeln!(
        out,
        "Range: {} to {} (end excluded).\n",
        time::format(reflection.from_ms),
        time::format(reflection.to_ms)
    );
    delivery(reflection, out);
    if reflection.groups.is_empty() {
        out.push_str("No attempt of a run in this range.\n");
        return;
    }
    for group in &reflection.groups {
        let _ = writeln!(out, "## {} ({})\n", repo(Some(&group.repo)), group.provider);
        let _ = writeln!(
            out,
            "Items {}, attempts {}, timed attempts {}, wall time {}, parked {}.\n",
            group.items,
            group.attempts,
            group.timed_attempts,
            span(group.wall_ms),
            span(group.parked_ms)
        );
        steps(group, out);
        sessions(group, out);
        tokens(group.tokens.as_ref(), out);
        slowest(&group.slowest, out);
    }
}

fn delivery(reflection: &Reflect, out: &mut String) {
    let Some(summary) = &reflection.delivery else {
        return;
    };
    out.push_str("## Delivery\n\n");
    let mut table = Table::new(&[
        ("repository", false),
        ("provider", false),
        ("model", false),
        ("effort", false),
        ("preset", false),
        ("first verdict passes", true),
        ("verified completed", true),
        ("cost samples", true),
        ("median eqv per card", true),
        ("total eqv", true),
    ]);
    let mut add_row = |label: String,
                       profile: [&str; 4],
                       verdicts: &FirstVerdicts,
                       completed: usize,
                       cost: &DeliveryCost| {
        let value = |n: Option<u64>| n.map_or_else(|| "unavailable".to_owned(), |n| n.to_string());
        let mut cells = vec![label];
        cells.extend(profile.map(str::to_owned));
        cells.extend([
            format!("{}/{}", verdicts.passed, verdicts.total),
            completed.to_string(),
            cost.samples.to_string(),
            value(cost.median),
            value(cost.total),
        ]);
        table.row(cells);
    };
    add_row(
        "Total".to_owned(),
        [""; 4],
        &summary.first_verdicts,
        summary.completed,
        &summary.eqv_per_completed_card,
    );
    for group in &reflection.delivery_groups {
        let profile = match &group.profile {
            DeliveryProfile::Mixed => ["mixed", "", "", ""],
            DeliveryProfile::Run {
                provider,
                model,
                effort,
                preset,
            } => [provider, model, effort, preset]
                .map(|dimension| dimension.as_deref().unwrap_or("unavailable")),
        };
        add_row(
            repo(Some(&group.repo)),
            profile,
            &group.first_verdicts,
            group.completed,
            &group.eqv_per_completed_card,
        );
    }
    table.render(out);
}

fn step_table(steps: Vec<&ReflectStep>, ranked: bool) -> Table {
    let mut columns = vec![
        ("step", false),
        ("total", true),
        ("median per attempt", true),
        ("p90 per attempt", true),
        ("slowest attempt", false),
        ("git processes", true),
    ];
    if ranked {
        columns.insert(1, ("share", true));
    }
    let mut table = Table::new(&columns);
    for step in steps {
        let mut cells = vec![
            step.step.clone(),
            span(step.total_ms),
            span(step.median_ms),
            span(step.p90_ms),
            format!(
                "{} attempt {} ({})",
                step.item,
                step.attempt,
                span(step.max_ms)
            ),
            step.git.to_string(),
        ];
        if ranked {
            cells.insert(1, percent_ppm(step.share_ppm.unwrap_or_default()));
        }
        table.row(cells);
    }
    table
}

fn steps(group: &ReflectGroup, out: &mut String) {
    out.push_str("**Where the time went**\n\n");
    // Mutant (`mutant_cli_reflect_nested_ranked`): rank nested steps with a share of zero.
    let (mut ranked, nested): (Vec<_>, Vec<_>) = group.steps.iter().partition(|step| {
        !step.nested || bosun_mutant::mutant!("mutant_cli_reflect_nested_ranked")
    });
    // Mutant (`mutant_cli_reflect_sorted_by_name`): sort the ranked steps by name.
    if bosun_mutant::mutant!("mutant_cli_reflect_sorted_by_name") {
        ranked.sort_by(|left, right| left.step.cmp(&right.step));
    }
    let mut table = step_table(ranked, true);
    table.row(vec![
        "other".to_owned(),
        percent(group.other_ms, group.wall_ms),
        span(group.other_ms),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ]);
    table.render(out);
    if !nested.is_empty() {
        out.push_str("inside the steps above\n\n");
        step_table(nested, false).render(out);
    }
}

fn sessions(group: &ReflectGroup, out: &mut String) {
    out.push_str("**Inside the sessions**\n\n");
    if let Some(gaps) = &group.tool_gaps {
        let _ = writeln!(
            out,
            "Calls missing a result {}, unattributable tool records {}.\n",
            gaps.missing_results, gaps.unattributable
        );
    }
    let Some(session) = &group.session else {
        let reason = group
            .session_reason
            .as_deref()
            .unwrap_or("Session timing is unavailable.");
        let _ = writeln!(out, "{reason}\n");
        return;
    };

    let share = |ms| percent(ms, session.session_ms);
    let _ = writeln!(
        out,
        "Model {} ({}), tools {} ({}), subagents {} ({}).\n",
        span(session.model_ms),
        share(session.model_ms),
        span(session.tools_ms),
        share(session.tools_ms),
        span(session.subagent_ms),
        share(session.subagent_ms)
    );
    let mut table = Table::new(&[
        ("command", false),
        ("calls", true),
        ("total", true),
        ("share of session", true),
        ("p90", true),
    ]);
    for command in &session.commands {
        table.row(vec![
            code_span(&command.subject),
            command.calls.to_string(),
            span(command.wall_ms),
            percent_ppm(command.share_ppm),
            span(command.p90_ms),
        ]);
    }
    table.render(out);
    if session.more_commands > 0 {
        let _ = writeln!(out, "and {} more\n", session.more_commands);
    }
}

fn tokens(tokens: Option<&ReflectTokens>, out: &mut String) {
    out.push_str("**Where the tokens went**\n\n");
    let Some(tokens) = tokens else {
        // Mutant (`mutant_cli_reflect_uncounted_as_zero`): print zero for uncounted tokens.
        if bosun_mutant::mutant!("mutant_cli_reflect_uncounted_as_zero") {
            out.push_str("0 eqv\n\n");
        } else {
            out.push_str("not counted: this provider's transcripts are not read\n\n");
        }
        return;
    };
    let mut table = Table::new(&[("category", false), ("eqv", true), ("share", true)]);
    for category in &tokens.by_category {
        table.row(vec![
            category.category.clone(),
            category.eqv.to_string(),
            percent_ppm(category.share_ppm),
        ]);
    }
    table.render(out);
    let _ = writeln!(
        out,
        "Cache-read share of the prompt {}, eqv per attempt (median) {}, eqv per commit {}.\n",
        percent_ppm(tokens.cache_read_share_ppm),
        tokens.eqv_per_attempt_median,
        tokens
            .eqv_per_commit
            .map_or_else(|| "n/a".to_owned(), |value| value.to_string())
    );
}

fn slowest(attempts: &[ReflectAttempt], out: &mut String) {
    out.push_str("**Slowest attempts**\n\n");
    let mut table = Table::new(&[
        ("item", false),
        ("attempt", true),
        ("wall time", true),
        ("session time", true),
        ("verdict time", true),
        ("eqv", true),
    ]);
    for attempt in attempts {
        table.row(vec![
            attempt.item.clone(),
            attempt.attempt.to_string(),
            span(attempt.wall_ms),
            span(attempt.session_ms),
            span(attempt.verdict_ms),
            attempt
                .eqv
                .map_or_else(String::new, |value| value.to_string()),
        ]);
    }
    table.render(out);
}
