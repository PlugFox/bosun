//! Codex CLI rollouts (#299), under `<codex home>/sessions/YYYY/MM/DD/`.
//!
//! Record types are an allowlist, [`KNOWN_TYPES`]. Of them:
//!
//! - `session_meta` sets the initial cwd and `turn_context` sets the model and cwd for the
//!   following responses. This context is checkpointed with the file offset.
//! - `token_usage_record` yields one [`Record::Message`] keyed by its API response id. The
//!   response's usage supplies the counts, with cache reads and writes taken out of input.
//! - An `event_msg` with type `token_count` yields a [`Record::LimitSample`] for each window
//!   reported in its rate limits. The same window can appear in either slot.
//! - A `response_item` tool call or output yields a [`Record::SessionTool`], keyed by its
//!   call id. Each side uses only its rollout record's timestamp. An unstamped item stays
//!   untimed even when a nearby event or the output text gives a duration.
//! - The others yield nothing.
//!
//! A line with an RFC 3339 timestamp passes it through whatever its outcome. Unknown types are
//! skipped and counted. Malformed lines and usage records yield gaps with fixed reasons.

use std::collections::BTreeMap;
use std::path::Path;

use bosun_core::{
    LimitSample, Message, Origin, SessionToolEvent, Tokens, Usage, WindowKey, publish::scrub,
};
use serde_json::{Map, Value};

use crate::layout::{FileKind, Located, Provider};
use crate::line::{LineParser, Outcome, gap};
use crate::record::{Record, SessionTool, Source};
use crate::shell::{self, Dialect};
use crate::time;

#[cfg(test)]
mod tests;

/// The provider name.
pub const PROVIDER: &str = "codex";
/// The version of this parser, recorded on every row it writes.
///
/// - 1: response usage and turn context.
/// - 2: read rate limit samples from token counts, including when reingesting old rollouts.
/// - 3: read tool call and output records. Use `bosun reingest` to recover events before an
///   existing file's checkpoint.
pub const PARSER_VERSION: u32 = 3;

const USAGE_TYPE: &str = "token_usage_record";

/// The record types this parser knows. Any other type is skipped and counted.
pub const KNOWN_TYPES: &[&str] = &[
    "session_meta",
    "turn_context",
    USAGE_TYPE,
    "world_state",
    "response_item",
    "event_msg",
    "compacted",
    "inter_agent_communication_metadata",
];

/// The parser of Codex rollout lines.
#[derive(Debug, Clone, Copy, Default)]
pub struct Parser;

impl Provider for Parser {
    fn locate(&self, path: &Path) -> Option<Located> {
        let stem = path
            .file_name()?
            .to_str()?
            .strip_prefix("rollout-")?
            .strip_suffix(".jsonl")?;
        let (prefix, id) = stem.split_at_checked(stem.len().checked_sub(36)?)?;
        let time = prefix.strip_suffix('-')?;
        let uuid = id.bytes().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        });
        if time.is_empty() || !uuid {
            return None;
        }
        Some(Located {
            window: WindowKey {
                session_id: id.to_owned(),
                agent_id: None,
            },
            kind: FileKind::Transcript,
        })
    }
}

impl LineParser for Parser {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    fn version(&self) -> u32 {
        PARSER_VERSION
    }

    fn usage_type(&self) -> Option<&'static str> {
        Some(USAGE_TYPE)
    }

    fn parse_line(&self, source: &Source, offset: u64, line: &[u8]) -> Outcome {
        self.parse_timed(source, offset, line).0
    }

    fn parse_timed(&self, source: &Source, offset: u64, line: &[u8]) -> (Outcome, Option<i64>) {
        self.parse_in(source, offset, line, None)
    }

    fn carry(&self, carried: Option<String>, line: &[u8]) -> Option<String> {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return carried;
        };
        let payload = &record["payload"];
        let kind = record["type"].as_str();
        let mut context = match kind {
            Some("session_meta") => Map::new(),
            Some("turn_context") => carried
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default(),
            _ => return carried,
        };
        if kind == Some("turn_context")
            && let Some(model) = payload["model"].as_str()
        {
            context.insert("model".to_owned(), Value::String(model.to_owned()));
        }
        if let Some(cwd) = payload["cwd"].as_str() {
            context.insert("cwd".to_owned(), Value::String(cwd.to_owned()));
        }
        Some(Value::Object(context).to_string())
    }

    fn parse_in(
        &self,
        source: &Source,
        offset: u64,
        line: &[u8],
        context: Option<&str>,
    ) -> (Outcome, Option<i64>) {
        let Ok(Value::Object(record)) = serde_json::from_slice::<Value>(line) else {
            return (
                Outcome::Gap(gap(offset, line, None, Vec::new(), "not a JSON object")),
                None,
            );
        };
        let ts_ms = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(time::parse_ms);
        let kind = record.get("type").and_then(Value::as_str);
        let make_gap = |reason| {
            Outcome::Gap(gap(
                offset,
                line,
                kind,
                record.keys().cloned().collect(),
                reason,
            ))
        };
        let payload = record.get("payload").unwrap_or(&Value::Null);
        let outcome = match kind {
            None => make_gap("no string `type`"),
            Some(USAGE_TYPE) => match message(source, payload, ts_ms, context) {
                Ok(message) => Outcome::Records(vec![Record::Message(message)]),
                Err(reason) => make_gap(reason),
            },
            Some("response_item") => match session_tool(source, payload, ts_ms) {
                Ok(record) => Outcome::Records(record.into_iter().collect()),
                Err(reason) => make_gap(reason),
            },
            Some("event_msg") if payload["type"].as_str() == Some("token_count") => {
                let limits = &payload["rate_limits"];
                // Mutant (`mutant_ingest_codex_null_slot_gap`): a null slot makes the line a gap.
                if bosun_mutant::mutant!("mutant_ingest_codex_null_slot_gap")
                    && ["primary", "secondary"]
                        .iter()
                        .any(|slot| limits.get(*slot).is_some_and(Value::is_null))
                {
                    make_gap("null rate limit slot")
                } else {
                    Outcome::Records(limit_samples(limits, ts_ms))
                }
            }
            Some(kind) if KNOWN_TYPES.contains(&kind) => Outcome::Records(Vec::new()),
            Some(unknown) => Outcome::Skipped {
                record_type: unknown.to_owned(),
            },
        };
        (outcome, ts_ms)
    }
}

fn session_tool(
    source: &Source,
    payload: &Value,
    ts_ms: Option<i64>,
) -> Result<Option<Record>, &'static str> {
    let event = match payload["type"].as_str() {
        Some("function_call" | "custom_tool_call") => {
            let name = payload["name"]
                .as_str()
                .filter(|name| identifier(name))
                .ok_or("no tool name")?;
            let head = if matches!(name, "exec_command" | "shell_command" | "shell") {
                let arguments = payload["arguments"]
                    .as_str()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok());
                arguments.as_ref().and_then(shell_head)
            } else {
                None
            };
            SessionToolEvent::Call {
                name: scrub(name),
                head,
            }
        }
        Some("local_shell_call") => SessionToolEvent::Call {
            name: "local_shell_call".to_owned(),
            head: argv_head(&payload["action"]["command"]),
        },
        Some("function_call_output" | "custom_tool_call_output") => SessionToolEvent::Result,
        _ => return Ok(None),
    };
    let call_id = payload["call_id"]
        .as_str()
        .filter(|id| identifier(id) && scrub(id) == *id)
        .ok_or("no tool call id")?;
    Ok(Some(Record::SessionTool(SessionTool {
        provider: PROVIDER.to_owned(),
        window: source.window.clone(),
        call_id: call_id.to_owned(),
        ts_ms,
        event,
    })))
}

fn identifier(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 256
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn basename(executable: &str) -> Option<&str> {
    let name = executable.rsplit(['/', '\\']).next()?;
    identifier(name).then_some(name)
}

fn argv_head(command: &Value) -> Option<String> {
    let executable = command.as_array()?.first()?.as_str()?;
    basename(executable).map(scrub)
}

fn shell_head(args: &Value) -> Option<String> {
    let command = args.get("cmd").or_else(|| args.get("command"))?;
    let Some(text) = command.as_str() else {
        return argv_head(command);
    };
    let parse = |dialect| {
        let executable = shell::literal_command(text, dialect)?;
        basename(&executable).map(scrub)
    };
    let shell = args["shell"]
        .as_str()
        .and_then(basename)
        .unwrap_or_default();
    match shell.to_ascii_lowercase().as_str() {
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => parse(Dialect::PowerShell),
        "bash" | "bash.exe" | "sh" | "zsh" => parse(Dialect::Posix),
        _ => {
            // Without a known shell, only keep heads both lexers agree on. In particular,
            // whitespace in a quoted assignment can be part of a credential.
            let posix = parse(Dialect::Posix)?;
            (parse(Dialect::PowerShell).as_ref() == Some(&posix)).then_some(posix)
        }
    }
}

/// Reads the window snapshots that this line reports. Unreported slots leave no record.
fn limit_samples(limits: &Value, ts_ms: Option<i64>) -> Vec<Record> {
    let (Some(observed_ms), Some(bucket)) = (ts_ms, limits["limit_id"].as_str()) else {
        return Vec::new();
    };
    let bucket: String = bucket.chars().take(LimitSample::BUCKET_CAP).collect();
    [("primary", 300), ("secondary", 10_080)]
        .into_iter()
        .filter_map(|(slot, slot_minutes)| {
            let window = &limits[slot];
            let window_minutes = u32::try_from(window["window_minutes"].as_u64()?).ok()?;
            if window_minutes == 0 {
                return None;
            }
            let used_percent = window["used_percent"].as_f64()?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the rounded basis point count is clamped to the stored range"
            )]
            let used_bp = (used_percent * 100.0).round().clamp(0.0, 10_000.0) as u32;
            let reset_ms = window["resets_at"]
                .as_i64()
                .and_then(|seconds| seconds.checked_mul(1_000));
            // Mutant (`mutant_ingest_codex_window_by_slot`): the slot fixes the window length.
            let window_minutes = if bosun_mutant::mutant!("mutant_ingest_codex_window_by_slot") {
                slot_minutes
            } else {
                window_minutes
            };
            Some(Record::LimitSample(LimitSample {
                provider: PROVIDER.to_owned(),
                bucket: bucket.clone(),
                window_minutes,
                used_bp,
                reset_ms,
                observed_ms,
            }))
        })
        .collect()
}

/// Reads a response's usage. The turn and thread totals are cumulative counters.
fn message(
    source: &Source,
    payload: &Value,
    ts_ms: Option<i64>,
    context: Option<&str>,
) -> Result<Message, &'static str> {
    let id = payload["response_id"]
        .as_str()
        .ok_or("no string `response_id`")?;
    let ts_ms = ts_ms.ok_or("no RFC 3339 `timestamp`")?;
    if payload["thread_id"].as_str() != Some(&source.window.session_id) {
        return Err("`thread_id` is not the thread of the file");
    }
    let context: Value = context
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let model = context["model"]
        .as_str()
        .ok_or("no turn context before the usage")?;
    let cwd = context["cwd"].as_str().unwrap_or_default();
    // Mutant (`mutant_ingest_codex_thread_usage`): bill the cumulative thread usage.
    let usage = if bosun_mutant::mutant!("mutant_ingest_codex_thread_usage") {
        &payload["thread_token_usage"]
    } else {
        &payload["usage"]
    };
    Ok(Message {
        provider: PROVIDER.to_owned(),
        id: id.to_owned(),
        origin: Origin {
            ts_ms,
            file: source.file.clone(),
            window: source.window.clone(),
        },
        model: model.to_owned(),
        cwd: cwd.to_owned(),
        usage: Usage {
            tokens: tokens(usage)?,
            raw: usage.clone(),
        },
        tool_calls: BTreeMap::new(),
    })
}

fn tokens(usage: &Value) -> Result<Tokens, &'static str> {
    let count = |key| {
        usage[key]
            .as_u64()
            .ok_or("a count is not an unsigned integer")
    };
    let input = count("input_tokens")?;
    let cache_read = count("cached_input_tokens")?;
    let cache_write_5m = count("cache_write_input_tokens")?;
    let output = count("output_tokens")?;
    for key in ["reasoning_output_tokens", "total_tokens"] {
        if usage.get(key).is_some() {
            count(key)?;
        }
    }
    // Mutant (`mutant_ingest_codex_cached_in_input`): bill cached and written input twice.
    let input = if bosun_mutant::mutant!("mutant_ingest_codex_cached_in_input") {
        input
    } else {
        input
            .saturating_sub(cache_read)
            .saturating_sub(cache_write_5m)
    };
    Ok(Tokens {
        input,
        cache_write_5m,
        cache_write_1h: 0,
        cache_read,
        output,
    })
}
