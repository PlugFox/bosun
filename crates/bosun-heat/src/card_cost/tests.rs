//! Synthetic delivery attribution and pricing.

use super::*;
use crate::metrics::tests::{ALPHA, T, message, tokens};

fn run(attempt: i64, session: &str, ended: Option<i64>) -> CompletionRun {
    CompletionRun {
        item: "alpha#1".to_owned(),
        repo: ALPHA.to_owned(),
        completed_ms: T + 10,
        accepted_attempt: 2,
        snapshot_body: Some("## Acceptance\n\n- [ ] First\n- [ ] Second".to_owned()),
        attempt,
        attempt_ended_ms: ended,
        provider: "claude".to_owned(),
        session: session.to_owned(),
        profile: bosun_store::RunProfile::default(),
        transcript_incomplete: false,
    }
}

#[test]
fn card_cost_scope_delivery_does_not_bill_pending_attempts() {
    let runs = [run(1, "pending", None), run(2, "accepted", Some(T + 9))];
    let usage = [
        message(
            "claude",
            "pending",
            None,
            "run",
            Some(ALPHA),
            T,
            tokens(600, 0, 0, 0),
        ),
        message(
            "claude",
            "accepted",
            None,
            "run",
            Some(ALPHA),
            T + 2,
            tokens(100, 0, 0, 0),
        ),
    ];
    let values = samples(&runs, &bosun_core::default_table(), &usage, |_| 2);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].eqv_per_acceptance_item, 50);
}
