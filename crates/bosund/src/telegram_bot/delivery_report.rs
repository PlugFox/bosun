//! Bounded repository reports over the same delivery cohorts as reflect.

use std::fmt::Write as _;

use bosun_heat::Scope;
use bosun_store::Reader;

use super::{Reply, chart, report};
use crate::{delivery, repo_set::Snapshot};

const DAY_MS: i64 = 86_400_000;
pub(super) const UNAVAILABLE: &str = "Delivery report unavailable.";

#[derive(Clone, Copy)]
pub(super) enum Window {
    Week,
    ThirtyDays,
}

impl Window {
    fn days(self) -> i64 {
        match self {
            Self::Week => 7,
            Self::ThirtyDays => 30,
        }
    }
}

pub(super) async fn answer(
    reader: &Reader,
    repos: &Snapshot,
    window: Window,
    name: Option<&str>,
    to_ms: i64,
) -> Reply {
    let selected = match (name, repos.list.as_slice()) {
        (Some(name), repos) => repos.iter().find(|(repo, _)| repo == name),
        (None, [repo]) => Some(repo),
        (None, []) => return Reply::Text("No repositories are available.".to_owned()),
        (None, _) => {
            return Reply::Text(
                "Choose a repository with /delivery 7d|30d [repo] or /menu [repo].".to_owned(),
            );
        }
    };
    let Some((name, repo)) = selected else {
        return Reply::Text("Unknown repository. Use its exact configured name.".to_owned());
    };

    let days = window.days();
    let scope = Scope {
        from_ms: to_ms - days * DAY_MS,
        to_ms,
        repo: Some(&repo.key),
    };
    let Ok(delivery) = delivery::read(reader, scope).await else {
        return Reply::Text(UNAVAILABLE.to_owned());
    };
    let summary = delivery.summary(scope.from_ms..scope.to_ms);
    let completed = summary.completed;
    let cost = summary.eqv_per_completed_card;
    let passed = summary.first_verdicts.passed;
    // Mutant (`mutant_expand_tg_delivery_uses_wrong_denominator`): use Done for first-pass.
    let observed = if bosun_mutant::mutant!("mutant_expand_tg_delivery_uses_wrong_denominator") {
        completed
    } else {
        summary.first_verdicts.total
    };
    let first_pass = percent(passed, observed);
    let cost_coverage = percent(cost.samples, completed);
    let label = format!("last {days} days");
    let mut caption = format!("Delivery report ({label}, {})", report::cap(name, 80));
    if let Some(rate) = first_pass {
        let _ = write!(
            caption,
            "\nFirst-pass: {passed}/{observed} observed first verdicts ({rate}%)."
        );
    } else {
        caption.push_str("\nFirst-pass: unavailable (0 observed first verdicts).");
    }
    let median = cost.median.map_or_else(
        || "median unavailable".to_owned(),
        |value| format!("median {value} EQV/card"),
    );
    let _ = write!(
        caption,
        "\nVerified Done: {completed}.\nSampled cost coverage: {}/{completed} ({median}).",
        cost.samples,
    );

    if first_pass.is_none() && cost.samples == 0 {
        return Reply::Text(caption);
    }
    chart::chart_reply(caption, move || {
        chart::render_delivery_report(&label, first_pass, completed, cost_coverage)
    })
    .await
}

fn percent(numerator: usize, denominator: usize) -> Option<usize> {
    (denominator != 0).then(|| {
        let denominator = denominator as u128;
        usize::try_from((numerator as u128 * 100 + denominator / 2) / denominator)
            .unwrap_or(usize::MAX)
    })
}
