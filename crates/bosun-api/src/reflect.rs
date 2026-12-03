//! The timing and token breakdown of ended and ongoing attempts (`reflect.get`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::RepoRef;

/// Result of `reflect.get` ([`crate::ReportParams`]). Attempts are selected by start time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reflect {
    pub identity: String,
    pub from_ms: i64,
    pub to_ms: i64,
    /// The repository asked for; `null` for every repository of the identity.
    pub repo: Option<RepoRef>,
    /// By repository path key, then provider.
    pub groups: Vec<ReflectGroup>,
    /// Delivery metrics for the first-verdict and verified completion cohorts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<ReflectDelivery>,
    /// Delivery cohorts partitioned by UTC time, including empty bins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_buckets: Option<Vec<DeliveryBucket>>,
    /// Delivery metrics by repository and recorded execution profile within this identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_groups: Vec<ReflectDeliveryGroup>,
}

/// Delivery metrics in one half-open interval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryBucket {
    pub from_ms: i64,
    pub to_ms: i64,
    pub delivery: ReflectDelivery,
}

/// Per-card delivery metrics in the selected half-open range.
///
/// Cost per acceptance item uses one sample per item's last successful Done transition
/// (`pass` or `flaky`) in the half-open range. The denominator is the top-level Acceptance
/// count of the attempt's snapshot. The numerator bills the recorded main and sub-agent messages
/// through the completion timestamp, at each message's model rates and then in input-equivalent
/// tokens of the price table's reference model. Only tracked run sessions of that attempt and
/// earlier attempts that ended by completion are eligible, including retries. A provider and
/// transcript ID pair is billed once per card, including on resume. Heat groups all of a card's
/// cost under the accepted attempt's last spawn provider and the card's repository.
///
/// A missing snapshot, a zero count, a run without a main usage message by completion, a source
/// file with unread bytes or parser-reported unbilled usage, or an unpriced message leaves out
/// the card's sample. Reports give the number of measured cards and display an absent median as
/// unavailable. Heat returns no row for a group without a measurement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectDelivery {
    pub completed: usize,
    pub retried: usize,
    pub queue_ms: DeliverySample,
    pub agent_ms: DeliverySample,
    pub checks_ms: DeliverySample,
    pub tokens: DeliverySample,
    #[serde(default)]
    pub first_verdicts: FirstVerdicts,
    #[serde(default)]
    pub eqv_per_completed_card: DeliveryCost,
    /// Input-equivalent tokens per top-level Acceptance item in the accepted snapshot.
    #[serde(default)]
    pub eqv_per_acceptance_item: DeliverySample,
}

/// One outcome per card whose earliest completed verdict ended in the range.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FirstVerdicts {
    pub total: usize,
    /// Cards whose first verdict exited successfully.
    pub passed: usize,
}

/// Whole input-equivalent tokens billed through verified Done, using the price table's
/// reference model. The same transcript and pricing coverage rules apply as for cost per
/// acceptance item. Cards can be measured regardless of the accepted snapshot's checklist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryCost {
    pub median: Option<u64>,
    /// Sum over the measured cards, unavailable when none were measured.
    pub total: Option<u64>,
    pub samples: usize,
}

/// The selected or observed profile of a run. Null dimensions are unavailable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeliveryProfile {
    Run {
        provider: Option<String>,
        model: Option<String>,
        effort: Option<String>,
        preset: Option<String>,
    },
    /// A completed card with more than one profile across the runs attributed to its delivery.
    Mixed,
}

/// The two delivery cohorts for one repository and profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectDeliveryGroup {
    pub repo: RepoRef,
    pub profile: DeliveryProfile,
    pub first_verdicts: FirstVerdicts,
    pub completed: usize,
    pub eqv_per_completed_card: DeliveryCost,
}

/// The median over the completions with recorded values, with its sample count.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliverySample {
    pub median: Option<u64>,
    pub samples: usize,
}

/// The attempts in one repository whose first session is of the same provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectGroup {
    pub repo: RepoRef,
    pub provider: String,
    /// Distinct items with an attempt in this group.
    pub items: u64,
    pub attempts: u64,
    /// Attempts with a stored timing row.
    pub timed_attempts: u64,
    /// Total time of the timed attempts, less their outermost parked time.
    pub wall_ms: u64,
    pub parked_ms: u64,
    /// Wall time outside every outermost step.
    pub other_ms: u64,
    /// Descending by total time, then by step name and nesting.
    pub steps: Vec<ReflectStep>,
    /// `null` when the group's tool figures are unavailable.
    pub session: Option<ReflectSession>,
    /// Why the group's tool figures are unavailable, if they are.
    pub session_reason: Option<String>,
    /// Known gaps in Codex tool timing, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_gaps: Option<ReflectToolGaps>,
    /// `null` when none of the group's run sessions has a stored message.
    pub tokens: Option<ReflectTokens>,
    /// Up to five timed attempts, longest wall time first, then by item and attempt.
    pub slowest: Vec<ReflectAttempt>,
}

/// Tool records that contributed no measured wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectToolGaps {
    /// Calls with no matching output record.
    pub missing_results: u64,
    /// Outputs with no matching call, or pairs without an interval in a measured run.
    pub unattributable: u64,
}

/// The time of the group's outermost session steps, with the calls of their run sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectSession {
    pub session_ms: u64,
    /// The union of tool call intervals per run session, bounded by `session_ms`.
    pub tools_ms: u64,
    /// Session time outside the tool call intervals counted in `tools_ms`.
    pub model_ms: u64,
    /// The union of subagent run intervals per session, measured separately from `tools_ms`
    /// and bounded by `session_ms`. It can overlap other calls.
    pub subagent_ms: u64,
    /// Calls whose result time is missing, or the total of the group's tool gaps when present.
    pub untimed_calls: u64,
    /// Up to 15 subjects, descending by total call duration, then by subject.
    pub commands: Vec<ReflectCommand>,
    /// How many subjects remain after the first 15.
    pub more_commands: u64,
}

/// The calls of one tool or shell command head, with timing figures from completed intervals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectCommand {
    /// The tool name and, for a shell, its scrubbed command head.
    pub subject: String,
    pub calls: u64,
    pub sessions: u64,
    /// The sum of the call durations, including calls that ran in parallel.
    pub wall_ms: u64,
    /// Parts per million of `session_ms`.
    pub share_ppm: u64,
    /// The nearest-rank 90th percentile of the call durations.
    pub p90_ms: u64,
    pub max_ms: u64,
}

/// One step name and nesting level across the timed attempts. Percentiles are nearest-rank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectStep {
    pub step: String,
    pub nested: bool,
    pub attempts: u64,
    pub spans: u64,
    pub total_ms: u64,
    /// Parts per million of group wall time; `null` for nested steps.
    pub share_ppm: Option<u64>,
    pub median_ms: u64,
    pub p90_ms: u64,
    pub max_ms: u64,
    /// The item and attempt in which this step took the longest.
    pub item: String,
    pub attempt: u32,
    /// Git commands counted in the spans.
    pub git: u64,
}

/// The stored token cost of the group's run sessions in whole input-equivalent tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectTokens {
    pub eqv: u64,
    /// Descending by eqv, then by category name.
    pub by_category: Vec<ReflectCategory>,
    /// Cache-read tokens as parts per million of all prompt tokens.
    pub cache_read_share_ppm: u64,
    /// The lower median over attempts with stored messages.
    pub eqv_per_attempt_median: u64,
    /// `null` when no commit is linked to the group's runs.
    pub eqv_per_commit: Option<u64>,
}

/// A category of stored tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectCategory {
    /// `input`, `output`, `cache_read` or `cache_write` (both cache write durations).
    pub category: String,
    pub tokens: u64,
    pub eqv: u64,
    /// Parts per million of the group's eqv.
    pub share_ppm: u64,
}

/// One timed attempt among the group's slowest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflectAttempt {
    pub item: String,
    pub attempt: u32,
    /// Its total time less outermost parked time.
    pub wall_ms: u64,
    pub session_ms: u64,
    pub verdict_ms: u64,
    /// `null` when none of this attempt's run sessions has a stored message.
    pub eqv: Option<u64>,
}
