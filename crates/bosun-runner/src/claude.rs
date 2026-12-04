//! The Claude Code runner (feature `claude`, #52).
//!
//! # The command
//!
//! Headless print mode with streamed JSON, the prompt on standard input:
//!
//! ```text
//! claude -p --output-format stream-json --verbose
//!        --session-id <pre-assigned uuid>            (resume: --resume <uuid>)
//!        --mcp-config <per-session file> --strict-mcp-config
//!        --setting-sources project
//!        --settings <per-session file>
//!        --append-system-prompt-file <file>
//!        --permission-mode dontAsk
//!        --tools Bash,Read,Edit,Write,Grep,Glob,TaskStop
//!        --allowedTools <rule>...
//!        --disallowedTools <push rule>... <protected rule>... <rule>...
//!        [--model <model>] [--effort <level>]
//! ```
//!
//! with `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` ([`AUTO_MEMORY_OFF`]) and
//! `CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS=0` ([`BG_WAIT_UNBOUNDED`]) and
//! `CLAUDE_CODE_ENTRYPOINT=bosun` ([`ENTRYPOINT`]) added to the environment.
//!
//! - `--strict-mcp-config` makes the CLI load the servers of `--mcp-config` only, so neither
//!   the user's nor the repository's own MCP configuration (`.mcp.json`) reaches the session.
//!   The file, from [`mcp_config`], holds `bosun` (the `bosun-mcp` server of #7) and the
//!   repository's `repo.<name>.mcp_servers` (#4), nothing else.
//! - `--setting-sources project` ([`SETTING_SOURCES`]): the user's own settings and hooks are
//!   not loaded into an unattended session, only the repository's shared settings.
//! - `--settings <file>`, for fresh, reset and resumed sessions alike: the file, from
//!   [`session_settings`], holds one `PreCompact` hook and nothing else. A long session may
//!   compact its context, and the task lives in the user message; the hook prints the item's
//!   compaction instructions ([`crate::prompt::Prompt::compaction`]), which Claude Code uses
//!   for the summary: keep the task verbatim, the verdict command, the protected paths, the
//!   attempt and the last verdict result, and attribute no approval to the user, who has said
//!   nothing since the run was armed. The hook never blocks (a blocked auto-compaction at the
//!   context limit fails the request). Hook entries merge across settings levels, so the
//!   repository's own hooks still run.
//! - Auto memory is off ([`AUTO_MEMORY_OFF`], #135): the identity's `CLAUDE_CONFIG_DIR` is the
//!   user's own, and its `projects/<project>/memory/` would carry one session's notes into the
//!   prompt of every later session, unreviewed. What an agent learns goes into its summary.
//! - The run waits for its background work without a ceiling ([`BG_WAIT_UNBOUNDED`], #201):
//!   the daemon's item caps bound the session instead, and a background subagent cut off at the
//!   CLI's ceiling loses its result.
//! - `--tools` offers only the built-in tools of [`BUILTIN_TOOLS`] (#297): the rest of the
//!   CLI's set costs every turn its definitions. `--help` (2.1.332) gives it as
//!   `--tools <tools...>`, names comma-joined; bosun passes one comma-joined argument.
//! - The tools of `bosun` and of the repository's servers are pre-allowed; the policy's
//!   rules follow. Push is denied unless the policy allows it ([`PUSH_RULES`]).
//! - `--disallowedTools` carries, after the push rules and before the policy's own deny rules,
//!   two `Edit(...)` rules for each protected path the session may not edit
//!   ([`protected_rules`]), so the CLI refuses such an edit when it happens; the guard before
//!   the verdict still judges every path the commits touch.
//! - `--effort <level>` is passed only when the card or the repository names a level (one of
//!   `bosun_core::EFFORT_LEVELS`, checked by the configuration and by lint); without one the
//!   CLI uses its own default.
//! - Each rule is one argument: a rule with a space (`Bash(git push:*)`) stays one rule.
//! - `--append-system-prompt-file` is accepted by the CLI although `--help` (2.1.329) lists
//!   only `--append-system-prompt`.
//!
//! # The stream (observed with Claude Code 2.1.329)
//!
//! One JSON object per line. The ones classification and the live tail read:
//!
//! - `{"type":"system","subtype":"init","session_id":...,"model":...,"permissionMode":...}`;
//!   `system` events with other subtypes (`hook_started`, `hook_response`, `thinking_tokens`)
//!   may come before and after it. Every event carries `session_id`; with `--session-id` it is
//!   the pre-assigned one.
//! - `{"type":"assistant","message":{"content":[{"type":"text"|"tool_use"|"thinking",...}]}}`
//!   and `{"type":"user","message":{"content":[{"type":"tool_result",...}]}}`.
//! - `{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":<epoch s>,
//!   "rateLimitType":"seven_day",...}}` after each API response.
//! - An API error is a synthetic assistant message: top-level `"error"` (`model_not_found`,
//!   `authentication_failed`), `"is_api_error_message":true`, `"api_error_status"` (404, 401),
//!   the message's model `<synthetic>`, its text the CLI's error line.
//! - The last line, `{"type":"result","subtype":...,"is_error":...,"api_error_status":...,
//!   "terminal_reason":...,"result":<final text>,"permission_denials":[...]}`. A normal end is
//!   `subtype` `success`, `is_error` false, `terminal_reason` `completed`, exit code 0. An API
//!   error is `is_error` true, `terminal_reason` `api_error`, exit code 1. A failure before the
//!   first turn (resuming an unknown session) is `subtype` `error_during_execution` with
//!   `errors`, exit code 1.
//! - A refused tool call (see the spike below): `{"type":"system","subtype":"permission_denied",
//!   "tool_name":...,"tool_use_id":...,"decision_reason_type":"rule","message":...}` when it
//!   happens, and one entry `{"tool_name":...,"tool_use_id":...,"tool_input":{...}}` of the
//!   result's `permission_denials` for each refusal of the session. A resumed session's result
//!   lists only the refusals of its own process, not those before the resume (observed with
//!   CLI 2.1.329, #209), so each run's denials are stored once.
//!
//! # Denials
//!
//! [`Runner::denials`] reads the refused calls from the tail: the `result` line's
//! `permission_denials` when the tail has a result line (of several, each denial once, by its
//! `tool_use_id`), otherwise (a session killed or crashed before its result) the
//! `permission_denied` events still in the tail. A denial's target is
//! the call's subject from `tool_input`: `command` for the shell tools,
//! `file_path` for the file tools, `path` or `pattern` for the search tools, `url` for fetches,
//! else the compact JSON of the input; capped at [`Denial::TARGET_CAP`] characters. Its reason
//! is the matching `permission_denied` event's `decision_reason_type` (by `tool_use_id`) when
//! the tail still has the event. A refusal by a repository's `PreToolUse` hook is not read: it
//! shows only as an error `tool_result`, which the bounded tail does not keep.
//!
//! **Inferred, not observed** (a limit cannot be produced on demand): a window limit is a
//! `rate_limit_event` whose `status` is `rejected`, with the reset in `resetsAt` and the window
//! in `rateLimitType` (`five_hour`, `seven_day`), and an API error with `"error":"rate_limit"`
//! and status 429; older CLIs wrote the error text as `Claude AI usage limit reached|<epoch s>`.
//! An overload is assumed to be the synthetic API error with `api_error_status` 529 and
//! `api_error_type` `overloaded_error` (the text `API Error: Repeated 529 Overloaded errors`),
//! and a `result` with status 529; a short rate limit is the same shape with `"error":
//! "rate_limit"`, status 429 and `rate_limit_error`, with no rejected `rate_limit_event`.
//! Neither the 529 nor the bare 429 can be produced on demand, so both shapes are inferred
//! (fixtures `overloaded.jsonl` and `rate-limited.jsonl`). Expired OAuth credentials are
//! assumed to take the observed shape of a rejected API key: `authentication_failed`, status
//! 401.
//!
//! # Background tasks
//!
//! **Inferred, not observed**: the shapes below are those of the Agent SDK's TypeScript
//! reference (<https://code.claude.com/docs/en/agent-sdk/typescript>, read on 2026-11-28); no
//! stream this crate has seen holds them, and the fixture `background-out.jsonl` is written
//! from the documentation. [`Runner::background`] reads them from every line (#201), for
//! [`crate::BackgroundTasks`] to count the tasks left out at exit:
//!
//! - `{"type":"system","subtype":"task_started","task_id":...,"task_type":...,
//!   "is_backgrounded":...,"ambient":...}`: with `is_backgrounded` true and `ambient` not true,
//!   [`BackgroundEvent::Started`]. `ambient` marks a task the CLI runs for its own operation,
//!   not the session's work.
//! - `{"type":"system","subtype":"task_updated","task_id":...,"patch":{"status":...,
//!   "is_backgrounded":...}}`: a foreground task moved to the background (`is_backgrounded`
//!   true) is `Started`; `status` `completed` or `failed` is [`BackgroundEvent::Ended`], not
//!   stopped; `killed` is `Ended`, stopped.
//! - `{"type":"system","subtype":"task_notification","task_id":...,"status":...,"ambient":...}`
//!   with `ambient` not true: `Ended`, stopped for `status` `stopped`.
//! - `{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":...,
//!   "ambient":...},...]}` (CLI 2.1.203 or later), the full live set:
//!   [`BackgroundEvent::Live`] of the ids of its entries whose `ambient` is not true.
//! - An `assistant` event whose `parent_tool_use_id` is null or absent (the main conversation,
//!   not a subagent): [`BackgroundEvent::Turn`].
//!
//! A line that is not JSON says nothing.
//!
//! # Classification
//!
//! In order:
//!
//! 1. Exit code 0 with a `result` that is not an error is [`Exit::Ok`].
//! 2. A rejected `rate_limit_event` is a window limit, [`Exit::Limit`]: its reset from the
//!    event's `resetsAt`, else from the legacy error text, else none (the daemon's default
//!    backoff); its window the event's `rateLimitType`, verbatim. An `allowed` event changes
//!    nothing.
//! 3. The legacy text `Claude AI usage limit reached|<epoch s>` is [`Exit::Limit`] with that
//!    reset and no window.
//! 4. A status 529 (on the API error or on the `result`), or an API error of kind `overloaded`
//!    or type `overloaded_error`, is [`Exit::Overloaded`]: retried soon, never a window limit.
//! 5. A `rate_limit` API error or a status 429 without a rejected event is
//!    [`Exit::RateLimited`]: a short rate limit, retried soon, never a window limit.
//! 6. An `authentication_failed` API error or a status 401 is [`Exit::Auth`].
//! 7. Anything else is [`Exit::Crash`].
//!
//! Only fields the CLI writes are read: the agent's own text, and the `result` text that
//! repeats it, never change the class.
//!
//! # Spike: a tool outside the allow list, headless
//!
//! Observed with `--permission-mode dontAsk` and with `manual`: the CLI does not wait for an
//! answer. The call is refused, a `{"type":"system","subtype":"permission_denied",
//! "tool_name":...}` event is written, the model gets an error `tool_result` ("Permission to
//! use Bash ... has been denied") and the session goes on; the denial is listed in the result's
//! `permission_denials`, and the session can still end normally with exit code 0. A call that
//! matches `--disallowedTools` is refused the same way even when the tool itself is allowed.
//! Read-only shell commands (`echo`) ran without being on the list: the CLI's own read-only
//! classification allows them. `--permission-prompt-tool` is not used in stage 1 (#7).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::{
    BackgroundEvent, Denial, Exit, LiveEntry, McpServer, ProcessExit, Runner, SessionContext,
    SessionId, Spawn, Tail,
};

/// The name of the daemon's MCP server in the per-session configuration.
pub const BOSUN_SERVER: &str = "bosun";

/// The tools of `bosun-mcp` in stage 1 (#7), pre-allowed.
pub const BOSUN_TOOLS: &[&str] = &["ask_question", "submit_summary", "note"];

/// The built-in tools a session is offered (`--tools`, #297); the MCP tools of
/// [`mcp_config`]'s servers come on top of them.
///
/// - `Bash`: the shell, for git, cargo and every other command.
/// - `Read`, `Edit`, `Write`: the file tools, byte-exact and reviewable as diffs.
/// - `Grep`, `Glob`: search, so a session reads the lines it needs rather than whole files.
/// - `TaskStop`: a session stops a background command of its own.
///
/// Every other built-in tool (`Task`, `Monitor`, `Cron*`, `Workflow`, `NotebookEdit`, the worktree
/// tools, ...) costs every turn its definition and is not used by an unattended session:
/// measured with Claude Code 2.1.332 (`--model haiku`, one MCP server of three tools), the
/// first turn's context was 38,233 tokens with the default set (30 built-in tools) and 9,003
/// with this list. `ToolSearch` is left out too: without it the CLI defers no tool, so the MCP
/// tools are in the list from the first turn and are called directly; with it they were
/// deferred and loaded through it, a turn more.
pub const BUILTIN_TOOLS: &[&str] = &["Bash", "Read", "Edit", "Write", "Grep", "Glob", "TaskStop"];

/// The deny rules that keep `git push` out of a session, for both shell tools of the CLI.
///
/// A rule matches a command prefix only, so `git -C . push` is not caught. The rules are a
/// courtesy to the agent; the enforcement is the agent environment without GitHub credentials
/// (#54).
pub const PUSH_RULES: &[&str] = &["Bash(git push:*)", "PowerShell(git push:*)"];

/// The setting sources an unattended session loads (`--setting-sources`): the repository's
/// shared `.claude/settings.json` only. Neither the user's settings under the identity's
/// `CLAUDE_CONFIG_DIR` (their hooks, allow rules and default mode are for interactive work) nor
/// the repository's git-ignored `settings.local.json` (also the user's) reach a run session;
/// the permission lists come from the policy on the command line (#62).
pub const SETTING_SOURCES: &str = "project";

/// The environment variable that turns Claude Code's auto memory off, and its value (#135):
/// "Set to `1` to disable auto memory ... When disabled, Claude does not create or load auto
/// memory files" (<https://code.claude.com/docs/en/env-vars>; also
/// <https://code.claude.com/docs/en/memory#enable-or-disable-auto-memory>). The variable rather
/// than `autoMemoryEnabled` through `--settings`: `0` forces auto memory on over the setting,
/// so the variable is the switch that wins, and no repository settings file can turn it back on.
pub const AUTO_MEMORY_OFF: (&str, &str) = ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");

/// The environment variable that lifts Claude Code's ceiling on waiting for background work at
/// the end of a `-p` run, and its value (#201). The documentation
/// (<https://code.claude.com/docs/en/env-vars>): "Ceiling in milliseconds on idle waiting for
/// background work, such as subagents and workflows, after the final turn in non-interactive
/// mode with the `-p` flag. Idle waiting starts over each time Claude takes a turn to handle a
/// background result. Default: `600000`, or 10 minutes. When idle waiting reaches the ceiling,
/// Claude Code stops waiting for the remaining background tasks. A running background command
/// that the main conversation started holds the run open past it. Set to `0` to wait
/// indefinitely. Requires Claude Code v2.1.182 or later". The headless page
/// (<https://code.claude.com/docs/en/headless>, "Background tasks at exit") adds that the CLI
/// "stops whatever is still running ... and drops its partial result".
///
/// `0` rather than a larger finite value: the daemon already bounds a session by the item's
/// caps (`hold.rs`'s `item_caps` kills an item over its eqv or wall-clock budget, and the
/// session shim caps it in worktree mode, `session::shim_cap`). A background subagent cut off
/// after ten idle minutes loses its result, and the agent's final summary may depend on it.
///
/// A known limit, not set here: `BASH_DEFAULT_TIMEOUT_MS` still bounds a background *command*
/// (10 minutes in a `-p` run whose prompt is text, as bosun's is).
pub const BG_WAIT_UNBOUNDED: (&str, &str) = ("CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS", "0");

/// The environment variable that names the client to Claude Code, and bosun's own name as its
/// value. Unset, a `-p` run labels itself `sdk-cli`; the label goes into every request
/// (`cc_entrypoint` of the billing header) and into the transcript's `entrypoint`.
/// anthropics/claude-code#97074 (#283) measured `sdk-cli` and `sdk-ts` drawing a subscription's limits
/// 1.8-3x faster than `cli` or `claude-vscode` for the same tokens; other front ends on `-p`
/// (T3 Code and another desktop app) answered with a label of their own. bosun names itself honestly rather
/// than posing as an interactive client. Whether its own label is weighted as `sdk-cli` is not
/// documented; the transcripts' `entrypoint` lets a reading of the window per label tell.
pub const ENTRYPOINT: (&str, &str) = ("CLAUDE_CODE_ENTRYPOINT", "bosun");

/// The prompt a resumed session receives.
pub const RESUME_PROMPT: &str = "The session was interrupted (a usage limit, a sleep or a \
restart). Continue the task where you left off, and end as the exit protocol says.";

/// The Claude Code runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeRunner {
    program: PathBuf,
}

impl ClaudeRunner {
    /// A runner that spawns `program`, the resolved `claude` executable.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn spawn(&self, session: [&str; 2], ctx: &SessionContext, stdin: String) -> Spawn {
        let mut args: Vec<OsString> = ["-p", "--output-format", "stream-json", "--verbose"]
            .map(OsString::from)
            .to_vec();
        args.extend(session.map(OsString::from));
        args.push("--mcp-config".into());
        args.push(ctx.mcp_config_file.clone().into());
        // Mutant (`mutant_runner_loose_mcp`): the session may load MCP servers of its own.
        if !bosun_mutant::mutant!("mutant_runner_loose_mcp") {
            args.push("--strict-mcp-config".into());
        }
        args.extend(["--setting-sources", SETTING_SOURCES].map(OsString::from));
        // Mutant (`mutant_runner_settings_not_passed`): the session's settings are left out.
        if !bosun_mutant::mutant!("mutant_runner_settings_not_passed") {
            args.push("--settings".into());
            args.push(ctx.settings_file.clone().into());
        }
        args.push("--append-system-prompt-file".into());
        args.push(ctx.system_prompt_file.clone().into());
        args.extend(["--permission-mode", "dontAsk"].map(OsString::from));
        // Mutant (`mutant_runner_all_builtin_tools`): the CLI's whole built-in set is offered.
        if !bosun_mutant::mutant!("mutant_runner_all_builtin_tools") {
            args.push("--tools".into());
            args.push(BUILTIN_TOOLS.join(",").into());
        }
        let allowed = allowed_tools(ctx);
        if !allowed.is_empty() {
            args.push("--allowedTools".into());
            args.extend(allowed.into_iter().map(OsString::from));
        }
        let denied = disallowed_tools(ctx);
        if !denied.is_empty() {
            args.push("--disallowedTools".into());
            args.extend(denied.into_iter().map(OsString::from));
        }
        if let Some(model) = &ctx.model {
            args.push("--model".into());
            args.push(model.into());
        }
        if let Some(effort) = &ctx.effort {
            args.push("--effort".into());
            args.push(effort.into());
        }
        // Mutant `mutant_runner_auto_memory_on` (#135): the switch is not passed.
        let mut env: Vec<(OsString, OsString)> =
            if bosun_mutant::mutant!("mutant_runner_auto_memory_on") {
                Vec::new()
            } else {
                vec![(AUTO_MEMORY_OFF.0.into(), AUTO_MEMORY_OFF.1.into())]
            };
        // Mutant (`mutant_runner_bg_wait_ceiling_kept`): the CLI's ceiling is left in place.
        if !bosun_mutant::mutant!("mutant_runner_bg_wait_ceiling_kept") {
            env.push((BG_WAIT_UNBOUNDED.0.into(), BG_WAIT_UNBOUNDED.1.into()));
        }
        // Mutant (`mutant_runner_entrypoint_unnamed`): the CLI labels the run `sdk-cli`.
        if !bosun_mutant::mutant!("mutant_runner_entrypoint_unnamed") {
            env.push((ENTRYPOINT.0.into(), ENTRYPOINT.1.into()));
        }
        Spawn {
            program: self.program.clone(),
            args,
            env,
            cwd: ctx.cwd.clone(),
            stdin: Some(stdin),
            refusal: None,
        }
    }
}

/// The rules of `--allowedTools`: the tools of `bosun`, every tool of the repository's MCP
/// servers, then the policy's rules.
#[must_use]
pub fn allowed_tools(ctx: &SessionContext) -> Vec<String> {
    let mut out: Vec<String> = BOSUN_TOOLS
        .iter()
        .map(|tool| format!("mcp__{BOSUN_SERVER}__{tool}"))
        .collect();
    out.extend(
        ctx.repo_mcp_servers
            .iter()
            .map(|name| format!("mcp__{name}")),
    );
    out.extend(ctx.policy.allow.iter().cloned());
    out
}

/// The rules of `--disallowedTools`: [`PUSH_RULES`] unless the policy allows push, the
/// [`protected_rules`] of each of the policy's protected paths, then the policy's rules.
#[must_use]
pub fn disallowed_tools(ctx: &SessionContext) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if !ctx.policy.allow_push {
        out.extend(PUSH_RULES.iter().map(|rule| (*rule).to_owned()));
    }
    // Mutant (`mutant_runner_no_protected_rules`): the protected paths get no rules.
    if !bosun_mutant::mutant!("mutant_runner_no_protected_rules") {
        out.extend(
            ctx.policy
                .protected
                .iter()
                .flat_map(|entry| protected_rules(entry)),
        );
    }
    out.extend(ctx.policy.deny.iter().cloned());
    out
}

/// The two deny rules of a protected path (#7), a repository-relative `/`-separated entry
/// without wildcards (`bosun_config::Policy::protected`).
///
/// - An entry with a `/` names that path: `Edit(/<entry>)` and `Edit(/<entry>/**)`, anchored at
///   the working directory, the top of the repository.
/// - A bare name names a file or directory of that name at any depth: `Edit(<entry>)` and
///   `Edit(**/<entry>/**)`.
/// - An entry starting with `!` or `#` gets a `\` before it, gitignore's escape, so it is never
///   a negation or a comment.
///
/// The syntax, from <https://code.claude.com/docs/en/permissions> ("Read and Edit"): "`Edit`
/// rules apply to all built-in tools that edit files", and `Write(path)` and `NotebookEdit`
/// rules are accepted but never matched, so only `Edit` rules are generated. Paths use gitignore
/// pattern syntax: "`/path` Path relative to the settings source", which for "CLI flags or
/// session rules" is "`<primary working directory>/path`"; "Bare filenames follow gitignore
/// semantics and match at any depth"; "`*` matches within a single path segment [...] while
/// `**` matches across directories"; "A deny or ask pattern that starts with `!` is a gitignore
/// negation"; "On Windows, paths are normalized to POSIX form before matching". Deny is
/// evaluated before allow, so the rules hold against the default `Edit` allowance. They "don't
/// apply to arbitrary subprocesses": the rules are a courtesy, refusing an edit as it happens;
/// the guard before the verdict is the lock. Bash command lines are not pattern-matched.
#[must_use]
pub fn protected_rules(entry: &str) -> [String; 2] {
    let entry = entry.trim_matches('/');
    let escaped = if entry.starts_with(['!', '#']) {
        format!("\\{entry}")
    } else {
        entry.to_owned()
    };
    if entry.contains('/') {
        [format!("Edit(/{escaped})"), format!("Edit(/{escaped}/**)")]
    } else {
        [format!("Edit({escaped})"), format!("Edit(**/{escaped}/**)")]
    }
}

/// Why [`mcp_config`] refused its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpConfigError {
    /// A server's configuration is not a JSON object.
    NotAnObject {
        /// The server.
        name: String,
    },
    /// Two servers share a name, or a repository server is named [`BOSUN_SERVER`].
    Duplicate {
        /// The name.
        name: String,
    },
}

impl std::fmt::Display for McpConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAnObject { name } => {
                write!(
                    f,
                    "the configuration of MCP server {name:?} is not a JSON object"
                )
            }
            Self::Duplicate { name } => write!(f, "MCP server {name:?} is configured twice"),
        }
    }
}

impl std::error::Error for McpConfigError {}

/// The per-session MCP configuration file's text: `{"mcpServers": {...}}` with `bosun`
/// (configured by `bosun_config`, a JSON object) and the repository's servers, nothing else.
///
/// # Errors
///
/// [`McpConfigError`] for a configuration that is not a JSON object or a repeated name.
pub fn mcp_config(bosun_config: &str, repo: &[McpServer]) -> Result<String, McpConfigError> {
    let object = |name: &str, config: &str| match serde_json::from_str::<Value>(config) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(McpConfigError::NotAnObject {
            name: name.to_owned(),
        }),
    };
    let mut servers = Map::new();
    servers.insert(BOSUN_SERVER.to_owned(), object(BOSUN_SERVER, bosun_config)?);
    for server in repo {
        let value = object(&server.name, &server.config)?;
        if servers.insert(server.name.clone(), value).is_some() {
            return Err(McpConfigError::Duplicate {
                name: server.name.clone(),
            });
        }
    }
    let mut root = Map::new();
    root.insert("mcpServers".to_owned(), Value::Object(servers));
    Ok(Value::Object(root).to_string())
}

/// How long the `PreCompact` hook of [`session_settings`] may run, in seconds.
pub const COMPACT_HOOK_TIMEOUT: u64 = 10;

/// Why [`session_settings`] refused its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    /// The instructions file's path holds a `'`, which the hook's single quotes cannot hold.
    Quote,
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Quote => f.write_str("the compaction instructions' path holds a single quote"),
        }
    }
}

impl std::error::Error for SettingsError {}

/// The per-session settings file's text (`--settings`): one `PreCompact` hook, for every
/// matcher, whose command `cat '<instructions_file>'` prints the compaction instructions
/// ([`crate::prompt::Prompt::compaction`]) for Claude Code to use in the summary. Nothing
/// else: no `disableAllHooks`, so the repository's own hooks keep their setting.
///
/// The path's `\` become `/`; inside single quotes such a path works in `sh`, in Git Bash and
/// in PowerShell (where `cat` is `Get-Content`), the shells Claude Code runs a hook with.
///
/// # Errors
///
/// [`SettingsError::Quote`] for a path holding a `'`: it is refused rather than quoted.
pub fn session_settings(instructions_file: &Path) -> Result<String, SettingsError> {
    let path = instructions_file.to_string_lossy().replace('\\', "/");
    if path.contains('\'') {
        return Err(SettingsError::Quote);
    }
    // Mutant (`mutant_runner_compaction_hook_dropped`): the settings hold no hook.
    if bosun_mutant::mutant!("mutant_runner_compaction_hook_dropped") {
        return Ok("{}".to_owned());
    }
    let settings = serde_json::json!({
        "hooks": {
            "PreCompact": [{
                "matcher": "",
                "hooks": [{
                    "type": "command",
                    "command": format!("cat '{path}'"),
                    "timeout": COMPACT_HOOK_TIMEOUT,
                }],
            }],
        },
    });
    Ok(settings.to_string())
}

impl Runner for ClaudeRunner {
    /// `--session-id` takes the daemon's id.
    fn assigns_session_id(&self) -> bool {
        true
    }

    fn command(&self, ctx: &SessionContext) -> Spawn {
        self.spawn(
            ["--session-id", ctx.session_id.as_str()],
            ctx,
            ctx.prompt.clone(),
        )
    }

    fn session_id(&self, line: &str) -> Option<SessionId> {
        let value: Value = serde_json::from_str(line).ok()?;
        SessionId::parse(value.get("session_id")?.as_str()?).ok()
    }

    fn live_entries(&self, line: &str) -> Vec<LiveEntry> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        match (
            text(&value, "type").as_deref(),
            text(&value, "subtype").as_deref(),
        ) {
            (Some("system"), Some("init")) => vec![LiveEntry::Started {
                model: text(&value, "model"),
            }],
            (Some("system"), Some("permission_denied")) => vec![LiveEntry::Denied {
                tool: text(&value, "tool_name").unwrap_or_default(),
            }],
            (Some("assistant"), _) if is_api_error(&value) => {
                vec![LiveEntry::Error(message_text(&value))]
            }
            (Some("assistant"), _) => content(&value)
                .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                    Some("text") => text(block, "text").map(LiveEntry::Text),
                    Some("tool_use") => text(block, "name").map(|name| LiveEntry::Tool { name }),
                    _ => None,
                })
                .collect(),
            (Some("result"), _) => vec![LiveEntry::Ended {
                is_error: value.get("is_error").and_then(Value::as_bool) != Some(false),
            }],
            _ => Vec::new(),
        }
    }

    fn commands(&self, line: &str) -> Vec<String> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        if value["type"].as_str() != Some("assistant") {
            return Vec::new();
        }
        content(&value)
            .filter(|block| {
                block["type"].as_str() == Some("tool_use")
                    && matches!(block["name"].as_str(), Some("Bash" | "PowerShell"))
            })
            .filter_map(|block| block["input"]["command"].as_str().map(str::to_owned))
            .collect()
    }

    fn background(&self, line: &str) -> Vec<BackgroundEvent> {
        // Mutant (`mutant_runner_background_uncounted`): no line says anything.
        if bosun_mutant::mutant!("mutant_runner_background_uncounted") {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        background_events(&value).into_iter().collect()
    }

    fn classify_exit(&self, exit: ProcessExit, tail: &Tail) -> Exit {
        classify(exit, &Seen::read(tail))
    }

    fn denials(&self, tail: &Tail) -> Vec<Denial> {
        // Mutant `mutant_runner_drop_denials`: the runner reads no denials.
        if bosun_mutant::mutant!("mutant_runner_drop_denials") {
            return Vec::new();
        }
        read_denials(tail)
    }

    fn resume_command(&self, id: &SessionId, ctx: &SessionContext) -> Spawn {
        self.spawn(["--resume", id.as_str()], ctx, RESUME_PROMPT.to_owned())
    }
}

/// The background event of one stream event (see the module doc's "Background tasks").
fn background_events(event: &Value) -> Option<BackgroundEvent> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    // Mutant (`mutant_runner_background_counts_ambient`): the CLI's own tasks count too.
    let ambient = |v: &Value| {
        !bosun_mutant::mutant!("mutant_runner_background_counts_ambient")
            && v.get("ambient").and_then(Value::as_bool) == Some(true)
    };
    let id = || text(event, "task_id");
    match (
        text(event, "type").as_deref(),
        text(event, "subtype").as_deref(),
    ) {
        (Some("system"), Some("task_started")) => {
            let backgrounded = event.get("is_backgrounded").and_then(Value::as_bool) == Some(true);
            (backgrounded && !ambient(event))
                .then(id)
                .flatten()
                .map(BackgroundEvent::Started)
        }
        (Some("system"), Some("task_updated")) => {
            let patch = event.get("patch")?;
            let id = id()?;
            match patch.get("status").and_then(Value::as_str) {
                Some("completed" | "failed") => {
                    return Some(BackgroundEvent::Ended { id, stopped: false });
                }
                Some("killed") => return Some(BackgroundEvent::Ended { id, stopped: true }),
                _ => {}
            }
            (patch.get("is_backgrounded").and_then(Value::as_bool) == Some(true))
                .then_some(BackgroundEvent::Started(id))
        }
        (Some("system"), Some("task_notification")) if !ambient(event) => {
            Some(BackgroundEvent::Ended {
                id: id()?,
                stopped: event.get("status").and_then(Value::as_str) == Some("stopped"),
            })
        }
        (Some("system"), Some("background_tasks_changed")) => Some(BackgroundEvent::Live(
            event
                .get("tasks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|task| !ambient(task))
                .filter_map(|task| text(task, "task_id"))
                .collect(),
        )),
        (Some("assistant"), _) if event.get("parent_tool_use_id").is_none_or(Value::is_null) => {
            Some(BackgroundEvent::Turn)
        }
        _ => None,
    }
}

/// The denials of a tail (see the module doc's "Denials").
fn read_denials(tail: &Tail) -> Vec<Denial> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let mut events: Vec<Value> = Vec::new();
    let mut listed: Option<Vec<Value>> = None;
    for line in tail.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match (
            text(&event, "type").as_deref(),
            text(&event, "subtype").as_deref(),
        ) {
            (Some("system"), Some("permission_denied")) => events.push(event),
            (Some("result"), _) => {
                // A session has one result line; should a tail hold more, a denial listed by
                // several is read once.
                let listed = listed.get_or_insert_with(Vec::new);
                for entry in event
                    .get("permission_denials")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let id = entry.get("tool_use_id").and_then(Value::as_str);
                    let repeated = id.is_some()
                        && listed
                            .iter()
                            .any(|e| e.get("tool_use_id").and_then(Value::as_str) == id);
                    if !repeated {
                        listed.push(entry.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let reason_of = |id: Option<&str>| {
        let id = id?;
        events
            .iter()
            .find(|e| e.get("tool_use_id").and_then(Value::as_str) == Some(id))
            .and_then(|e| text(e, "decision_reason_type"))
    };
    match listed {
        Some(listed) => listed
            .iter()
            .map(|entry| Denial {
                tool: text(entry, "tool_name").unwrap_or_default(),
                target: entry.get("tool_input").and_then(target_of),
                reason: reason_of(entry.get("tool_use_id").and_then(Value::as_str)),
            })
            .collect(),
        None => events
            .iter()
            .map(|event| Denial {
                tool: text(event, "tool_name").unwrap_or_default(),
                target: None,
                reason: text(event, "decision_reason_type"),
            })
            .collect(),
    }
}

/// The subject of a tool call from its `tool_input`: `command` (the shells), `file_path` (the
/// file tools), `path` or `pattern` (the search tools), `url` (fetches), else the compact JSON
/// of the input; capped at [`Denial::TARGET_CAP`] characters. `None` for a missing or empty
/// input.
fn target_of(input: &Value) -> Option<String> {
    let named = ["command", "file_path", "path", "pattern", "url"]
        .iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str));
    let target = match named {
        Some(text) => text.to_owned(),
        None if input.is_null() || input.as_object().is_some_and(Map::is_empty) => return None,
        None => input.to_string(),
    };
    Some(cap_chars(&target, Denial::TARGET_CAP))
}

/// `text` cut to at most `cap` characters, on a character boundary.
fn cap_chars(text: &str, cap: usize) -> String {
    match text.char_indices().nth(cap) {
        Some((at, _)) => text[..at].to_owned(),
        None => text.to_owned(),
    }
}

fn content(event: &Value) -> impl Iterator<Item = &Value> {
    event
        .pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The text blocks of an assistant event, joined.
fn message_text(event: &Value) -> String {
    content(event)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// An assistant event the CLI synthesised for an API error.
fn is_api_error(event: &Value) -> bool {
    event.get("is_api_error_message").and_then(Value::as_bool) == Some(true)
        || event.get("error").is_some_and(Value::is_string)
}

/// An API error as the CLI reported it.
#[derive(Debug, Default)]
struct ApiError {
    /// The CLI's error kind (`rate_limit`, `authentication_failed`, ...).
    kind: Option<String>,
    /// The API's error type (`api_error_type`: `overloaded_error`, `rate_limit_error`, ...).
    error_type: Option<String>,
    status: Option<u64>,
    text: String,
}

/// The `result` event.
#[derive(Debug)]
struct ResultEvent {
    is_error: bool,
    subtype: Option<String>,
    status: Option<u64>,
}

/// What the tail holds that classification reads.
#[derive(Debug, Default)]
struct Seen {
    result: Option<ResultEvent>,
    api_error: Option<ApiError>,
    /// A `rate_limit_event` was rejected.
    rejected: bool,
    /// The `resetsAt` of the last rejected `rate_limit_event`, if it had one.
    rejected_reset: Option<u64>,
    /// The `rateLimitType` of the last rejected `rate_limit_event`, if it had one.
    rejected_window: Option<String>,
    /// The agent's last text. Read only by a mutant.
    last_text: Option<String>,
}

impl Seen {
    fn read(tail: &Tail) -> Self {
        let mut seen = Self::default();
        for line in tail.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue; // a torn line, or something that is not the CLI's
            };
            match event.get("type").and_then(Value::as_str) {
                Some("result") => {
                    seen.result = Some(ResultEvent {
                        is_error: event.get("is_error").and_then(Value::as_bool) != Some(false),
                        subtype: event
                            .get("subtype")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        status: event.get("api_error_status").and_then(Value::as_u64),
                    });
                }
                Some("assistant") if is_api_error(&event) => {
                    seen.api_error = Some(ApiError {
                        kind: event
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        error_type: event
                            .get("api_error_type")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        status: event.get("api_error_status").and_then(Value::as_u64),
                        text: message_text(&event),
                    });
                }
                Some("assistant") => {
                    let text = message_text(&event);
                    if !text.is_empty() {
                        seen.last_text = Some(text);
                    }
                }
                Some("rate_limit_event") => {
                    let info = event.get("rate_limit_info");
                    let status = info.and_then(|i| i.get("status")).and_then(Value::as_str);
                    if status == Some("rejected") {
                        seen.rejected = true;
                        seen.rejected_reset =
                            info.and_then(|i| i.get("resetsAt")).and_then(Value::as_u64);
                        // Mutant (`mutant_runner_window_unread`): the window is never read.
                        seen.rejected_window =
                            if bosun_mutant::mutant!("mutant_runner_window_unread") {
                                None
                            } else {
                                info.and_then(|i| i.get("rateLimitType"))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            };
                    }
                }
                _ => {}
            }
        }
        seen
    }

    fn status_is(&self, code: u64) -> bool {
        self.api_error.as_ref().and_then(|e| e.status) == Some(code)
            || self.result.as_ref().and_then(|r| r.status) == Some(code)
    }

    fn kind_is(&self, kind: &str) -> bool {
        self.api_error.as_ref().and_then(|e| e.kind.as_deref()) == Some(kind)
    }

    fn type_is(&self, error_type: &str) -> bool {
        self.api_error
            .as_ref()
            .and_then(|e| e.error_type.as_deref())
            == Some(error_type)
    }
}

fn classify(exit: ProcessExit, seen: &Seen) -> Exit {
    if bosun_mutant::mutant!("mutant_runner_question_from_text")
        && seen.last_text.as_deref().is_some_and(|t| t.contains('?'))
    {
        // Mutant (`mutant_runner_question_from_text`): a question in the agent's text is taken
        // for a question.
        return Exit::Question;
    }

    if exit.code == Some(0) && seen.result.as_ref().is_some_and(|r| !r.is_error) {
        return Exit::Ok;
    }

    let legacy = seen.api_error.as_ref().and_then(|e| legacy_reset(&e.text));
    if !bosun_mutant::mutant!("mutant_runner_limit_is_crash") {
        // (a) A rejected window.
        if seen.rejected {
            return Exit::Limit {
                reset: seen.rejected_reset.or(legacy).map(epoch),
                window: seen.rejected_window.clone(),
            };
        }
        // (b) The legacy text with its reset, no window named.
        if let Some(reset) = legacy {
            return Exit::Limit {
                reset: Some(epoch(reset)),
                window: None,
            };
        }
    }

    // (c) An overload.
    if seen.status_is(529) || seen.kind_is("overloaded") || seen.type_is("overloaded_error") {
        // Mutant (`mutant_runner_overload_is_window_limit`): an overload parks as a window limit.
        if bosun_mutant::mutant!("mutant_runner_overload_is_window_limit") {
            return Exit::Limit {
                reset: None,
                window: None,
            };
        }
        return Exit::Overloaded;
    }

    // (d) A short rate limit: no window was rejected.
    if seen.kind_is("rate_limit") || seen.status_is(429) {
        // Mutant (`mutant_runner_rate_limit_is_window_limit`): it parks as a window limit.
        if bosun_mutant::mutant!("mutant_runner_rate_limit_is_window_limit") {
            return Exit::Limit {
                reset: None,
                window: None,
            };
        }
        return Exit::RateLimited;
    }

    if seen.kind_is("authentication_failed") || seen.status_is(401) {
        return Exit::Auth;
    }

    let status = exit
        .code
        .map_or_else(|| "killed".to_owned(), |code| format!("exit code {code}"));
    let reason = match &seen.result {
        None => format!("{status}, no result event"),
        Some(result) if result.is_error => format!(
            "{status}, result {} with an error",
            result.subtype.as_deref().unwrap_or("without a subtype")
        ),
        Some(_) => format!("{status} after a successful result"),
    };
    Exit::Crash { reason }
}

/// The reset of the legacy limit text `Claude AI usage limit reached|<epoch s>`.
fn legacy_reset(text: &str) -> Option<u64> {
    let (_, after) = text.split_once("usage limit reached|")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Epoch seconds, or milliseconds when the number is too large to be seconds.
fn epoch(value: u64) -> SystemTime {
    let duration = if value >= 100_000_000_000 {
        Duration::from_millis(value)
    } else {
        Duration::from_secs(value)
    };
    SystemTime::UNIX_EPOCH + duration
}

#[cfg(test)]
pub(crate) mod tests;
