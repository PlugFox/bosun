//! Metrics and the report (#6, #12, #26, #27).
//!
//! The report has two parts that never mix:
//!
//! - [`exact`]: every number is a raw token count, a sum of them, or a cost and eqv computed
//!   from them at query time with the stored prices (#3, "The bill"); the context curve is
//!   here, since prompt sizes are measured counts.
//! - [`estimates`]: the cost of tool results by tool and by file, repeated reads and the cost
//!   of finding, which guess a result's tokens from its bytes ([`BYTES_PER_TOKEN`]) and price
//!   its stay in the cache. Nothing estimated is added to an exact figure.
//!
//! The loop's sections (#72) follow the same split: an item's runs, with the commits linked to
//! them by the sessions' commit ranges, are exact; interactive sessions inferred for an item are
//! an estimate and never part of the item's runs (#3).
//!
//! The definitions are those of the `bosun_api::Report` and `bosun_api::Estimates` types; this
//! crate computes them from the rows `bosun-store` reads and holds no SQL of its own.
//!
//! [`metrics`] computes the generic metrics of heat (#11 D, `bosun_api::HeatMetrics`) per
//! repository, provider and session kind, each labelled exact or estimate and comparable
//! across providers or not; the detectors test them.
//!
//! [`detect`] runs the detectors of heat (#11 D) over the same rows: deterministic rules, each
//! with a threshold and a named remedy class, silent below a minimum sample: D1-D3 over the
//! files read, F1, F2, R1, V1, S1, B1 and A1 over the items' histories (flaky tests, refused
//! calls, slow verdicts, slow loop steps, budget stops, items that needed another attempt),
//! C1, N1 and U1 over the context, X1, T1 and M1 over the tool calls.
//!
//! [`reconcile`] turns one evaluation's findings into the writes of heat's proposals: a
//! finding is a proposal at the second evaluation that saw a newly finished session of its
//! repository ([`newest_session`], [`reconcile_fresh`]), deduplicated, cooled down and
//! rate-limited. [`link`] links a proposal to the item that landed its remedy (its card's item,
//! or a `Proposal: <key>` line in the card) and records the landing with an annotation
//! ([`landed`]); an evaluation links the landings before it reconciles ([`plan`]). [`measure`]
//! is the follow-up of a landed proposal one window after its landing: the detector's metric
//! recomputed over the frozen window and the window after the landing, for one provider, with
//! the file guard; [`standings`] flags a detector whose proposals rarely move their metric.
//! [`evaluate`] reads one repository's window (and the windows of the follow-ups due) and
//! returns that batch; the daemon writes it.

mod card_cost;
mod curve;
mod delivery;
mod detect;
mod estimate;
mod evaluate;
mod exact;
mod followup;
mod items;
mod landing;
mod metrics;
mod reconcile;
mod reflect;

pub use card_cost::{CardCost, card_costs};
pub use delivery::{Delivery, read_delivery};
pub use detect::{
    ANY_PROVIDER, AttemptsEvidence, BUDGET_STOPS, BudgetEvidence, CommandEvidence,
    DENIED_TARGET_ACROSS_ITEMS, DenialEvidence, Detection, Detector, DirectoryEvidence,
    DocumentEvidence, Evidence, FILE_READ_ACROSS_RUNS, FILE_REREAD_IN_SESSION,
    FINDING_BY_DIRECTORY, FLAKY_TEST_ACROSS_ATTEMPTS, FLAKY_TESTS_IN_ONE_MODULE, FailedItem,
    FileEvidence, Finding, INSTRUCTION_FILES, ITEMS_WITH_FAILED_ATTEMPTS, Insufficient,
    MEDIA_SHARE, MIN_PARSER_VERSION, MediaEvidence, NO_TOOL_FIGURES, REINGEST_NEEDED,
    REPEATED_COMMAND, SLOW_STEP, SLOW_VERDICT, START_CONTEXT, SlowRun, StartEvidence, StepAttempt,
    StepEvidence, TOOL_PROVIDER, TOOL_WALL_TIME, TestAttempt, TestEvidence, Thresholds,
    UNCHANGED_FILE_READ_BYTES, UNOPENED_DOCUMENTS, VerdictEvidence, WallEvidence, detect,
};
pub use estimate::{BYTES_PER_TOKEN, estimates};
pub use evaluate::{Evaluation, SETTLE_MS, WINDOW_MS, evaluate, newest_session};
pub use exact::{Scope, exact};
pub use followup::{
    DIR_READ_BYTES_PER_CLOSED_ITEM, Decision, DetectorStanding, decision, measure, scaled,
    standings,
};
pub use items::item_row;
pub use landing::{LinkItem, landed, link, plan};
pub use metrics::{Exactness, Inputs, Metric, heat_metrics, metrics};
pub use reconcile::{
    EVIDENCE_CAP, MAX_ACTIVE, MAX_NEW, Reconciled, Summary, name_subjects, proposal_remedy,
    reconcile, reconcile_fresh, subject_path,
};
pub use reflect::{reflect, reflection};
