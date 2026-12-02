//! Records to assembled messages, in memory: the fold the store performs row by row (#3,
//! "Dedup and assembly"). The fold rules are order-independent, and limit samples pass
//! through in the order they were added.

use std::collections::{BTreeMap, BTreeSet};

use bosun_core::{Message, earliest, merge};

use crate::record::{FileTouch, LimitSample, Record, SessionCheck, SessionTool, ToolResult};

/// A fold of records from any number of files.
#[derive(Debug, Default, Clone)]
pub struct Assembly {
    /// By (provider, message id).
    messages: BTreeMap<(String, String), Message>,
    /// By (provider, `tool_use` id).
    results: BTreeMap<(String, String), ToolResult>,
    session_tools: Vec<SessionTool>,
    touches: BTreeSet<FileTouch>,
    /// By (provider, session id): the record with the largest offset.
    checks: BTreeMap<(String, String), SessionCheck>,
    limit_samples: Vec<LimitSample>,
}

impl Assembly {
    /// Folds one record in.
    pub fn add(&mut self, record: Record) {
        match record {
            Record::Message(message) => {
                let key = (message.provider.clone(), message.id.clone());
                let merged = match self.messages.remove(&key) {
                    // The key is the merge key, so the two always match.
                    Some(known) => merge(known, message.clone()).unwrap_or(message),
                    None => message,
                };
                self.messages.insert(key, merged);
            }
            Record::ToolResult(result) => {
                let key = (result.provider.clone(), result.tool_use_id.clone());
                self.results
                    .entry(key)
                    .and_modify(|known| {
                        known.result_bytes = known.result_bytes.max(result.result_bytes);
                        known.is_error |= result.is_error;
                        known.ts_ms = earliest(known.ts_ms, result.ts_ms);
                        known.media_bytes = known.media_bytes.max(result.media_bytes);
                    })
                    .or_insert(result);
            }
            Record::SessionTool(tool) => self.session_tools.push(tool),
            Record::FileTouch(touch) => {
                self.touches.insert(touch);
            }
            Record::SessionCheck(check) => {
                let key = (check.provider.clone(), check.session_id.clone());
                match self.checks.get(&key) {
                    Some(known) if known.offset >= check.offset => {}
                    _ => {
                        self.checks.insert(key, check);
                    }
                }
            }
            Record::LimitSample(sample) => self.limit_samples.push(sample),
        }
    }

    /// Every message, with the results of its tool calls applied, ordered by (provider, id).
    #[must_use]
    pub fn messages(&self) -> Vec<Message> {
        self.messages
            .values()
            .map(|message| {
                let mut message = message.clone();
                for (id, call) in &mut message.tool_calls {
                    if let Some(result) = self.results.get(&(message.provider.clone(), id.clone()))
                    {
                        call.result_bytes = call.result_bytes.max(result.result_bytes);
                        call.is_error |= result.is_error;
                        call.result_ts_ms =
                            if bosun_mutant::mutant!("mutant_ingest_result_time_from_call") {
                                // Mutant `mutant_ingest_result_time_from_call`: a result's time is
                                // its call's.
                                call.call_ts_ms
                            } else {
                                earliest(call.result_ts_ms, result.ts_ms)
                            };
                        call.result_media_bytes = call.result_media_bytes.max(result.media_bytes);
                    }
                }
                message
            })
            .collect()
    }

    /// Every file touch, deduplicated.
    pub fn touches(&self) -> impl Iterator<Item = &FileTouch> {
        self.touches.iter()
    }

    /// The last session check of each (provider, session).
    pub fn checks(&self) -> impl Iterator<Item = &SessionCheck> {
        self.checks.values()
    }

    /// Every reported limit sample, in the order it was added.
    pub fn limit_samples(&self) -> impl Iterator<Item = &LimitSample> {
        self.limit_samples.iter()
    }

    /// The session tool events in input order. The store pairs them by window and call id.
    pub fn session_tools(&self) -> impl Iterator<Item = &SessionTool> {
        self.session_tools.iter()
    }
}
