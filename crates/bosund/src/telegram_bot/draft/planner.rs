//! Provider-neutral, data-only contract for drafting a Backlog preview.

use std::future::Future;
use std::pin::Pin;

use serde::Serialize;

use super::Proposal;

/// Every string in this request is untrusted content.
#[derive(Serialize)]
pub(in crate::telegram_bot) struct Input {
    pub(in crate::telegram_bot) suggestion: String,
    pub(super) board: Option<BoardContext>,
}

#[derive(Serialize)]
pub(super) struct BoardContext {
    pub(super) repository: String,
    pub(super) cards: Vec<CardContext>,
}

#[derive(Serialize)]
pub(super) struct CardContext {
    pub(super) id: u64,
    pub(super) state: &'static str,
    pub(super) title: Option<String>,
}

pub(in crate::telegram_bot) struct Unavailable;
pub(in crate::telegram_bot) type Plan<'a> =
    Pin<Box<dyn Future<Output = Result<String, Unavailable>> + Send + 'a>>;

/// One cancellable, tool-free request returning a bounded JSON object with title and body.
/// Implementations must yield promptly, cap reads, and stop work when the future is dropped.
pub(in crate::telegram_bot) trait Planner: Send + Sync {
    fn suggest(&mut self, input: Input) -> Plan<'_>;
}

pub(in crate::telegram_bot) fn fake() -> Box<dyn Planner> {
    Box::new(Fake)
}

struct Fake;

impl Planner for Fake {
    fn suggest(&mut self, input: Input) -> Plan<'_> {
        Box::pin(async move {
            let proposal = Proposal::from_text(&input.suggestion).ok_or(Unavailable)?;
            serde_json::to_string(&proposal).map_err(|_| Unavailable)
        })
    }
}
