//! Bounded dashboard observations for one repository card.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptTimelineParams {
    pub identity: String,
    pub repo: String,
    pub card: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptTimeline {
    pub identity: String,
    pub repo: String,
    pub card: u64,
    /// Up to 20 attempts, newest first.
    pub attempts: Vec<AttemptTimelineEntry>,
    pub older_attempts: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptTimelineEntry {
    pub attempt: u32,
    pub started_ms: i64,
    pub state: TimelineAttemptState,
    /// Recorded outermost session time, when available.
    pub session_ms: Option<u64>,
    /// Completed lease waits observed during the attempt. This can overlap the other timings.
    pub resource_wait_ms: Option<u64>,
    /// Recorded outermost parked time, when available.
    pub parked_ms: Option<u64>,
    /// Recorded outermost short verification time across all runs, when available.
    pub verdict_ms: Option<u64>,
    /// The latest 10 recorded verification runs, in run order.
    pub verifications: Vec<TimelineVerification>,
    pub older_verifications: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineAttemptState {
    Running,
    Waiting,
    Pending,
    Passed,
    PassedOnRepeat,
    Failed,
    TimedOut,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineVerification {
    pub run: u32,
    pub result: TimelineVerificationResult,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineVerificationResult {
    Pass,
    Fail,
    Timeout,
    Unready,
    Pending,
    Incomplete,
}
