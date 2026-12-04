//! The Codex CLI runner (feature `codex`, #299), as measured with Codex CLI 0.172.0 on Windows
//! (#299, its comment "Card 0: probes on Windows"; the scrubbed captures are
//! `fixtures/codex-stream/` and `fixtures/codex/`).
//!
//! # The command
//!
//! `codex exec` with one JSON event a line on standard output, the user prompt on standard
//! input (the `-` argument):
//!
//! ```text
//! codex exec --json --ignore-user-config -s workspace-write
//!            -c approval_policy="never" --thread-source bosun -C <cwd>
//!            [--add-dir <dir>]...
//!            [-c windows.sandbox="elevated"]                 (Windows only)
//!            [-m <model>] [-c model_reasoning_effort="<effort>"]
//!            [-c developer_instructions="<system prompt>"]
//!            -c mcp_servers.<name>.<key>=<value>...
//!            -c shell_environment_policy.exclude=["BOSUN_AGENT_CREDENTIAL"]
//!            -                                               (resume: resume <thread id> -)
//! ```
//!
//! with `CODEX_HOME` set to the identity's Codex home (where the rollout is written and read
//! back) and the `bosun` server's credential ([`CREDENTIAL_VAR`]) added to the environment.
//!
//! - `--ignore-user-config`: neither the user's `config.toml` nor its MCP servers reach the
//!   session. Without that file the Windows sandbox has no setting, and every shell command is
//!   refused, so `windows.sandbox="elevated"` is set explicitly on Windows ([`WINDOWS_SANDBOX`]).
//! - `-s workspace-write` with `approval_policy="never"`: the session writes its working tree,
//!   and nothing waits for an approval nobody gives. Never `--ephemeral` (the rollout is the
//!   transcript and the source of a limit's reset), never
//!   `--dangerously-bypass-approvals-and-sandbox`, never `danger-full-access`.
//! - `--thread-source bosun` labels the thread as bosun's.
//! - The system prompt: [`crate::prompt::Prompt::system`] is under 9 000 characters, so it goes
//!   in argv as `developer_instructions` (read from [`SessionContext::system_prompt_file`]) with
//!   room to spare under the Windows command-line limit; 0.172.0 has no file form of that key
//!   (`model_instructions_file` replaces Codex's own base instructions rather than adding to
//!   them). A prompt whose TOML form exceeds [`INSTRUCTIONS_ARGV_MAX`] goes at the head of
//!   standard input instead, on the first turn only: Codex keeps the first turn's text in the
//!   thread, so a resume sends [`RESUME_PROMPT`], preceded by the daemon's note after a command
//!   guard refusal. The short form of the system prompt is a configuration entry passed on
//!   every command.
//! - A system prompt file that cannot be read never lets a session run without the unattended
//!   rules and the exit protocol (#308): the command names it as `model_instructions_file`
//!   instead, which Codex reads when it loads its configuration, so the session fails at
//!   startup with the file named on standard error (an [`Exit::Crash`]), as a missing MCP
//!   configuration does. This is read from Codex's configuration handling, not measured.
//!
//! # Writable directories
//!
//! Each directory in [`SessionContext::writable_dirs`] adds one `--add-dir <dir>` to the
//! `workspace-write` sandbox, in the order given. These options follow `-C <cwd>` on both a
//! fresh command and a resume.
//!
//! # MCP servers and the credential
//!
//! Codex takes no MCP configuration file: the servers are `-c mcp_servers...` entries, read
//! from the per-session file [`SessionContext::mcp_config_file`] (Claude's
//! `{"mcpServers": {...}}`, from `claude::mcp_config`; the daemon writes it before
//! spawn), so one file serves both providers. Of each server, `command`, `args`, `cwd`, `url`
//! and the plain `env` values are passed. `bosun` is also `required=true`, its tools
//! ([`BOSUN_TOOLS`]) are `approval_mode="approve"` (under `approval_policy="never"` an
//! unapproved MCP call is refused), and its credential is never in argv: it is taken out of the
//! server's `env`, put in the `codex` process's environment ([`Spawn::env`]) and forwarded to
//! the server alone with `env_vars=["BOSUN_AGENT_CREDENTIAL"]`, while
//! `shell_environment_policy.exclude` keeps it out of the model's shell (measured: the server
//! saw it, the shell did not). A file that cannot be read leaves `bosun` with `required=true`
//! and no command, so the session fails at startup (a [`Exit::Crash`]) rather than running
//! without it.
//!
//! # The policy
//!
//! [`crate::ToolPolicy`] is Claude rule syntax. Codex has no flag for a denied push or for the
//! protected paths yet (#299 decisions 1 and 2), so the command takes none of the policy: the
//! guard before the verdict is the enforcement, as it is for every provider. The daemon runs a
//! Codex card only in worktree mode and never where the policy lets a session push (#309).
//! When the repository sets `policy.command_guard`, the daemon checks each command reported
//! as started and stops refused commands, typically within about a second. This saves the time
//! of a slow command and explains the refusal on resume. Commands can already have taken
//! effect by then. The Codex sandbox is independent of this check.
//!
//! # What a sandboxed command can read and run
//!
//! In #299, the smoke of 2026-12-01 used `codex sandbox -P :workspace` with Codex CLI 0.172.0
//! and the elevated sandbox on Windows 11. The sandbox user could not read the user profile,
//! including the `gh` hosts file, operator token, Codex `auth.json`, `.ssh` and `.gitconfig`.
//! It could not write outside the worktree and could read every tested file outside the profile,
//! including another identity's checkout. Codex has no read deny list. `bosun doctor`'s
//! `codex_reads` check warns about credentials and other identities' databases outside the
//! profile (#302).
//!
//! In the #312 smoke, `cargo` ran and the `typos` shim under the operator profile returned
//! `Access is denied`. Tools and configuration used by a session need a path the sandbox user
//! can read. `bosun doctor` checks `git`, `cargo` and the identity's `codex_probe` programs in
//! the sandbox.
//!
//! # The stream
//!
//! `thread.started {thread_id}` (the session id: Codex assigns it, nothing is pre-assigned),
//! `turn.started`, `item.started`/`item.completed {item}` with `item.type` `agent_message`,
//! `command_execution`, `mcp_tool_call` or `error` (a non-fatal notice), a top-level `error`,
//! then `turn.completed {usage}` or `turn.failed {error.message}`. `exec` has no background
//! tasks.
//!
//! # The ends
//!
//! Success is exit 0 with `turn.completed`, whatever `error` events came before it (a transient
//! error the CLI retried and recovered from, #308); every other end is exit 1. A failed turn
//! says why
//! in an `error` event and in `turn.failed`: a window limit ([`USAGE_LIMIT`]; the reset only in
//! local time, so it is read from the rollout, see below), a 429 after the retries
//! ([`RATE_LIMITED`]), a 503 ([`OVERLOADED`]), a 401 ([`UNAUTHORIZED`]). A startup failure has
//! an empty standard output and the reason on standard error; so has the resume of a thread
//! with no rollout ([`NO_ROLLOUT`]). Both are [`Exit::Crash`]: a non-JSON line in the tail
//! (standard error, when the daemon keeps it there) is the reason.
//!
//! The reset of a window limit is in the thread's rollout,
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread_id>.jsonl`: the last
//! `event_msg`/`token_count` record whose `rate_limits` has a spent window (`used_percent`
//! 100, `primary` first) gives `resets_at` (epoch seconds) and `window_minutes` (the window is
//! named `<minutes>m`, such as `300m`). A window whose `resets_at` is already past was spent by
//! an earlier limit of the thread and is skipped: a past reset is no reset (#308).
//!
//! A server name that is not a bare TOML key (a `.` or a space in it) is quoted in the
//! `mcp_servers.<name>` key (#308).

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::{
    BackgroundEvent, Denial, Exit, LiveEntry, ProcessExit, Runner, SessionContext, SessionId,
    Spawn, Tail,
};

/// The name of the `bosun-mcp` server of the session.
pub const BOSUN_SERVER: &str = "bosun";

/// The tools of `bosun-mcp`, approved for the session (`commit` only exists with its
/// `--commit-tool`; approving it otherwise is harmless).
pub const BOSUN_TOOLS: &[&str] = &["ask_question", "submit_summary", "note", "commit"];

/// The variable that carries `bosun-mcp`'s scoped credential.
pub const CREDENTIAL_VAR: &str = "BOSUN_AGENT_CREDENTIAL";

/// The `-c` entry that makes the Windows sandbox work without the user's configuration.
pub const WINDOWS_SANDBOX: &str = r#"windows.sandbox="elevated""#;

/// The longest `developer_instructions` entry put in argv, in characters; a longer system
/// prompt goes on standard input. Well under the Windows limit of 32 767 characters for the
/// whole command line, which Rust's quoting of `"` and `\` can nearly double.
pub const INSTRUCTIONS_ARGV_MAX: usize = 14_000;

/// The standard input of a resumed session.
pub const RESUME_PROMPT: &str = "The session was interrupted (a usage limit, a sleep or a \
restart). Continue the task where you left off, and end as the exit protocol says.";

/// A window limit, with or without its reset (`limit-with-reset.jsonl`,
/// `limit-without-reset.jsonl`: "You’ve hit your usage limit. ..."; the apostrophe varies).
pub const USAGE_LIMIT: &str = "hit your usage limit";

/// A plain 429 after the retries (`throttle.jsonl`).
pub const RATE_LIMITED: &[&str] = &["429 Too Many Requests", "exceeded retry limit"];

/// The provider is overloaded (`overload.jsonl`: "unexpected status 503 Service
/// Unavailable: The server is overloaded, ..."), matched without case.
pub const OVERLOADED: &[&str] = &["503 service unavailable", "overloaded"];

/// Authentication failed (`unauthorized.jsonl`: "unexpected status 401 Unauthorized: ..."), or
/// the CLI asks for a sign-in; matched without case.
pub const UNAUTHORIZED: &[&str] = &[
    "401 unauthorized",
    "codex login",
    "sign in again",
    "log in again",
];

/// The resume of a thread with no rollout (`resume-unknown-thread.stderr`).
pub const NO_ROLLOUT: &str = "no rollout found for thread id";

/// What a failed command's output says when the sandbox refused it
/// (`fresh-sandbox-denial.jsonl`: `Permission denied`).
pub const SANDBOX_REFUSALS: &[&str] =
    &["Permission denied", "Access is denied", "blocked by policy"];

/// The Codex CLI runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRunner {
    program: PathBuf,
    codex_home: PathBuf,
}

impl CodexRunner {
    /// A runner that spawns `program`, the resolved `codex` executable, with `CODEX_HOME` set
    /// to `codex_home`, the identity's Codex home (where the rollouts are).
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, codex_home: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            codex_home: codex_home.into(),
        }
    }

    /// The command, with `tail_args` last and `stdin` as the user prompt. `resumed`: the
    /// command resumes a thread, whose first turn already holds a system prompt that went on
    /// standard input, so it is not sent again.
    fn spawn(
        &self,
        ctx: &SessionContext,
        tail_args: &[&str],
        stdin: String,
        resumed: bool,
    ) -> Spawn {
        let mut args: Vec<OsString> = vec!["exec".into(), "--json".into()];
        // Mutant (`mutant_codex_user_config`): the user's configuration is loaded.
        if !bosun_mutant::mutant!("mutant_codex_user_config") {
            args.push("--ignore-user-config".into());
        }
        // Mutant (`mutant_codex_ephemeral`): the session leaves no rollout.
        if bosun_mutant::mutant!("mutant_codex_ephemeral") {
            args.push("--ephemeral".into());
        }
        args.extend(["-s", "workspace-write"].map(OsString::from));
        config(&mut args, r#"approval_policy="never""#);
        args.extend(["--thread-source", "bosun", "-C"].map(OsString::from));
        args.push(ctx.cwd.clone().into());
        // Mutant (`mutant_codex_add_dir_dropped`): no directories are added to the sandbox.
        let mut writable_args = ctx
            .writable_dirs
            .iter()
            .filter(|_| !bosun_mutant::mutant!("mutant_codex_add_dir_dropped"))
            .flat_map(|dir| [OsString::from("--add-dir"), dir.clone().into_os_string()]);
        // Mutant (`mutant_codex_add_dir_after_resume`): the flags follow the resume tail.
        let after_resume = resumed && bosun_mutant::mutant!("mutant_codex_add_dir_after_resume");
        if !after_resume {
            args.extend(writable_args.by_ref());
        }
        if cfg!(windows) {
            config(&mut args, WINDOWS_SANDBOX);
        }
        if let Some(model) = &ctx.model {
            args.push("-m".into());
            args.push(model.into());
        }
        if let Some(effort) = &ctx.effort {
            config(
                &mut args,
                &format!("model_reasoning_effort={}", toml_string(effort)),
            );
        }
        let mut stdin = stdin;
        let mut refusal = None;
        match std::fs::read_to_string(&ctx.system_prompt_file) {
            Ok(system) => {
                let entry = format!("developer_instructions={}", toml_string(&system));
                if entry.chars().count() <= INSTRUCTIONS_ARGV_MAX {
                    config(&mut args, &entry);
                } else if !resumed {
                    stdin = format!("{system}\n\n{stdin}");
                }
            }
            // Mutant (`mutant_codex_prompt_optional`): the session runs without the prompt.
            Err(_) if bosun_mutant::mutant!("mutant_codex_prompt_optional") => {}
            // Fail closed, decided here (#311): the command carries a refusal naming the file,
            // and the daemon starts nothing. The file is also named as
            // `model_instructions_file`, which Codex reads when it loads its configuration: a
            // second guard only, should a caller start the command anyway.
            Err(e) => {
                // Mutant (`mutant_codex_prompt_left_to_codex`): no refusal; Codex is started
                // and left to fail on the file itself.
                if !bosun_mutant::mutant!("mutant_codex_prompt_left_to_codex") {
                    refusal = Some(format!(
                        "the system prompt file {} cannot be read ({e}): Codex is not started",
                        ctx.system_prompt_file.display()
                    ));
                }
                config(
                    &mut args,
                    &format!(
                        "model_instructions_file={}",
                        toml_string(&ctx.system_prompt_file.to_string_lossy())
                    ),
                );
            }
        }
        let mut env: Vec<(OsString, OsString)> =
            vec![("CODEX_HOME".into(), self.codex_home.clone().into())];
        let servers = std::fs::read_to_string(&ctx.mcp_config_file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("mcpServers").and_then(Value::as_object).cloned());
        match servers {
            Some(servers) => {
                for (name, server) in &servers {
                    if let Some(credential) = mcp_server(&mut args, name, server) {
                        env.push((CREDENTIAL_VAR.into(), credential.into()));
                    }
                }
            }
            None => config(
                &mut args,
                &format!("mcp_servers.{BOSUN_SERVER}.required=true"),
            ),
        }
        config(
            &mut args,
            &format!(
                "shell_environment_policy.exclude=[{}]",
                toml_string(CREDENTIAL_VAR)
            ),
        );
        args.extend(tail_args.iter().map(OsString::from));
        if after_resume {
            args.extend(writable_args);
        }
        Spawn {
            program: self.program.clone(),
            args,
            env,
            cwd: ctx.cwd.clone(),
            stdin: Some(stdin),
            refusal,
        }
    }

    /// The thread's rollout files, newest last by name (the name starts with the time).
    fn rollouts(&self, thread_id: &str) -> Vec<PathBuf> {
        let suffix = format!("-{thread_id}.jsonl");
        let mut out = Vec::new();
        let mut dirs = vec![self.codex_home.join("sessions")];
        for _ in 0..3 {
            dirs = dirs
                .iter()
                .filter_map(|dir| std::fs::read_dir(dir).ok())
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
        }
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            out.extend(
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
                    }),
            );
        }
        out.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        out
    }

    /// The reset and the window of the spent window the thread's rollout records last, of
    /// those not reset by `now`: a window whose `resets_at` is past was spent by an earlier
    /// limit of the thread (yesterday's, say), so it says nothing about this one, and a past
    /// reset is no reset (#308).
    fn limit_reset(
        &self,
        thread_id: Option<&str>,
        now: SystemTime,
    ) -> (Option<SystemTime>, Option<String>) {
        let Some(thread_id) = thread_id else {
            return (None, None);
        };
        let mut found = (None, None);
        for path in self.rollouts(thread_id) {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                if let Some(spent) = spent_window(line)
                    && spent.0.is_none_or(|reset| reset > now)
                {
                    found = spent;
                }
            }
        }
        found
    }
}

/// Appends `-c <entry>`.
fn config(args: &mut Vec<OsString>, entry: &str) {
    args.push("-c".into());
    args.push(entry.into());
}

/// The `-c mcp_servers.<name>...` entries of one server; returns the credential taken out of
/// `bosun`'s `env`.
fn mcp_server(args: &mut Vec<OsString>, name: &str, server: &Value) -> Option<String> {
    let key = format!("mcp_servers.{}", toml_key(name));
    let is_bosun = name == BOSUN_SERVER;
    let text = |field: &str| server.get(field).and_then(Value::as_str);
    if let Some(command) = text("command") {
        config(args, &format!("{key}.command={}", toml_string(command)));
    }
    if let Some(list) = server.get("args").and_then(Value::as_array) {
        let items: Vec<String> = list
            .iter()
            .filter_map(Value::as_str)
            .map(toml_string)
            .collect();
        config(args, &format!("{key}.args=[{}]", items.join(", ")));
    }
    if let Some(cwd) = text("cwd") {
        config(args, &format!("{key}.cwd={}", toml_string(cwd)));
    }
    if let Some(url) = text("url") {
        config(args, &format!("{key}.url={}", toml_string(url)));
    }
    let mut credential = None;
    let mut plain = Vec::new();
    for (var, value) in server
        .get("env")
        .and_then(Value::as_object)
        .unwrap_or(&Map::new())
    {
        let Some(value) = value.as_str() else {
            continue;
        };
        if var == CREDENTIAL_VAR {
            // Only `bosun`'s credential is forwarded; another server's copy is dropped.
            if is_bosun {
                credential = Some(value.to_owned());
            }
            // Mutant (`mutant_codex_credential_in_argv`): the credential is an `env` entry in
            // argv.
            if !bosun_mutant::mutant!("mutant_codex_credential_in_argv") {
                continue;
            }
        }
        plain.push(format!("{}={}", toml_string(var), toml_string(value)));
    }
    if !plain.is_empty() {
        config(args, &format!("{key}.env={{{}}}", plain.join(", ")));
    }
    if is_bosun {
        config(args, &format!("{key}.required=true"));
        config(
            args,
            &format!("{key}.env_vars=[{}]", toml_string(CREDENTIAL_VAR)),
        );
        for tool in BOSUN_TOOLS {
            config(
                args,
                &format!(r#"{key}.tools.{tool}.approval_mode="approve""#),
            );
        }
    }
    credential
}

/// `name` as one TOML key: bare when it is one (ASCII letters, digits, `-` and `_`), else
/// quoted, so a server named `my.server` or `my server` stays one key of `mcp_servers` (#308).
fn toml_key(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if bare {
        name.to_owned()
    } else {
        toml_string(name)
    }
}

/// `text` as a TOML basic string.
fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The spent window of one rollout line, if it is a `token_count` with one.
fn spent_window(line: &str) -> Option<(Option<SystemTime>, Option<String>)> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("token_count") {
        return None;
    }
    let limits = payload.get("rate_limits")?;
    ["primary", "secondary"].iter().find_map(|which| {
        let window = limits.get(which)?;
        let used = window.get("used_percent").and_then(Value::as_f64)?;
        (used >= 100.0).then(|| {
            (
                window
                    .get("resets_at")
                    .and_then(Value::as_u64)
                    .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
                window
                    .get("window_minutes")
                    .and_then(Value::as_u64)
                    .map(|m| format!("{m}m")),
            )
        })
    })
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// What the tail says about the session's end.
#[derive(Debug, Default)]
struct Seen {
    thread_id: Option<String>,
    completed: bool,
    /// The message of the last `turn.failed` or top-level `error`.
    failure: Option<String>,
    /// The last line that is not JSON (standard error).
    other: Option<String>,
}

impl Seen {
    fn read(tail: &Tail) -> Self {
        let mut seen = Self::default();
        for line in tail.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                if !line.trim().is_empty() {
                    seen.other = Some(line.trim().to_owned());
                }
                continue;
            };
            match text_of(&event, "type") {
                Some("thread.started") => {
                    seen.thread_id = text_of(&event, "thread_id").map(str::to_owned);
                }
                Some("turn.started") => {
                    seen.completed = false;
                    seen.failure = None;
                }
                Some("turn.completed") => seen.completed = true,
                Some("error") => seen.failure = text_of(&event, "message").map(str::to_owned),
                Some("turn.failed") => {
                    seen.completed = false;
                    seen.failure = event
                        .get("error")
                        .and_then(|e| text_of(e, "message"))
                        .map(str::to_owned)
                        .or(seen.failure.take())
                        .or_else(|| Some("turn.failed".to_owned()));
                }
                _ => {}
            }
        }
        seen
    }
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    let lower = text.to_lowercase();
    needles.iter().any(|n| lower.contains(&n.to_lowercase()))
}

/// Codex gives the command's outer shell argv in POSIX quoting, including on Windows.
fn command_of(command: &str) -> String {
    // Mutant (`mutant_codex_command_wrapped`): the guard sees the wrapper too.
    if !bosun_mutant::mutant!("mutant_codex_command_wrapped")
        && let Some(words) = shlex::split(command)
    {
        let mut words = words.into_iter();
        if let Some(program) = words.next() {
            let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
            let lower = name.to_ascii_lowercase();
            let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
            if matches!(stem, "pwsh" | "powershell" | "bash" | "sh" | "zsh" | "cmd")
                && words.any(|word| matches!(word.as_str(), "-Command" | "-c" | "-lc" | "/c"))
                && let Some(inner) = words.next()
            {
                return inner;
            }
        }
    }
    command.to_owned()
}

impl Runner for CodexRunner {
    /// `codex exec` assigns its own thread id (`thread.started`), and resumes by it.
    fn assigns_session_id(&self) -> bool {
        false
    }

    fn command(&self, ctx: &SessionContext) -> Spawn {
        self.spawn(ctx, &["-"], ctx.prompt.clone(), false)
    }

    fn session_id(&self, line: &str) -> Option<SessionId> {
        let event: Value = serde_json::from_str(line).ok()?;
        if text_of(&event, "type") != Some("thread.started") {
            return None;
        }
        SessionId::parse(text_of(&event, "thread_id")?).ok()
    }

    fn live_entries(&self, line: &str) -> Vec<LiveEntry> {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let item = event.get("item").unwrap_or(&Value::Null);
        let entry = match (text_of(&event, "type"), text_of(item, "type")) {
            (Some("thread.started"), _) => Some(LiveEntry::Started { model: None }),
            (Some("item.completed"), Some("agent_message")) => {
                text_of(item, "text").map(|t| LiveEntry::Text(t.to_owned()))
            }
            (Some("item.started"), Some("command_execution")) => Some(LiveEntry::Tool {
                name: "shell".to_owned(),
            }),
            (Some("item.started"), Some("mcp_tool_call")) => Some(LiveEntry::Tool {
                name: format!(
                    "mcp__{}__{}",
                    text_of(item, "server").unwrap_or_default(),
                    text_of(item, "tool").unwrap_or_default()
                ),
            }),
            (Some("error"), _) => {
                text_of(&event, "message").map(|m| LiveEntry::Error(m.to_owned()))
            }
            (Some("turn.completed"), _) => Some(LiveEntry::Ended { is_error: false }),
            (Some("turn.failed"), _) => Some(LiveEntry::Ended { is_error: true }),
            _ => None,
        };
        entry.into_iter().collect()
    }

    fn commands(&self, line: &str) -> Vec<String> {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let item = &event["item"];
        if text_of(&event, "type") != Some("item.started")
            || text_of(item, "type") != Some("command_execution")
        {
            return Vec::new();
        }
        text_of(item, "command")
            .map(command_of)
            .into_iter()
            .collect()
    }

    fn wants_command_guard(&self) -> bool {
        true
    }

    fn background(&self, _line: &str) -> Vec<BackgroundEvent> {
        Vec::new()
    }

    fn classify_exit(&self, exit: ProcessExit, tail: &Tail) -> Exit {
        let seen = Seen::read(tail);
        // A turn that finished is a success whatever errors it reported and recovered from
        // on the way (a transient 503 retried, say, #308).
        let finished = exit.code == Some(0) && seen.completed;
        // Mutant (`mutant_codex_error_beats_completion`): a recorded error wins over
        // `turn.completed`.
        if finished && !bosun_mutant::mutant!("mutant_codex_error_beats_completion") {
            return Exit::Ok;
        }
        if let Some(message) = &seen.failure {
            if message.contains(USAGE_LIMIT) {
                let (reset, window) =
                    self.limit_reset(seen.thread_id.as_deref(), SystemTime::now());
                return Exit::Limit { reset, window };
            }
            if contains_any(message, RATE_LIMITED) {
                return Exit::RateLimited;
            }
            if contains_any(message, OVERLOADED) {
                // Mutant (`mutant_codex_overload_is_limit`): an overload parks as a window
                // limit.
                if bosun_mutant::mutant!("mutant_codex_overload_is_limit") {
                    return Exit::Limit {
                        reset: None,
                        window: None,
                    };
                }
                return Exit::Overloaded;
            }
            if contains_any(message, UNAUTHORIZED) {
                return Exit::Auth;
            }
            return Exit::Crash {
                reason: message.clone(),
            };
        }
        if finished {
            return Exit::Ok;
        }
        if seen
            .other
            .as_deref()
            .is_some_and(|other| contains_any(other, UNAUTHORIZED))
        {
            return Exit::Auth;
        }
        let status = exit
            .code
            .map_or_else(|| "killed".to_owned(), |code| format!("exit {code}"));
        let reason = match (&seen.other, &seen.thread_id, seen.completed) {
            (Some(other), _, _) => format!("{status}: {other}"),
            (None, None, _) => format!("{status} before thread.started"),
            (None, Some(_), true) => format!("{status} after turn.completed"),
            (None, Some(_), false) => format!("{status} with no turn.completed"),
        };
        Exit::Crash { reason }
    }

    fn denials(&self, tail: &Tail) -> Vec<Denial> {
        tail.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| text_of(event, "type") == Some("item.completed"))
            .filter_map(|event| {
                let item = event.get("item")?;
                let refused = text_of(item, "type") == Some("command_execution")
                    && text_of(item, "status") == Some("failed")
                    && contains_any(
                        text_of(item, "aggregated_output").unwrap_or_default(),
                        SANDBOX_REFUSALS,
                    );
                refused.then(|| Denial {
                    tool: "shell".to_owned(),
                    target: text_of(item, "command")
                        .map(|c| c.chars().take(Denial::TARGET_CAP).collect()),
                    reason: Some("sandbox".to_owned()),
                })
            })
            .collect()
    }

    fn resume_command(&self, id: &SessionId, ctx: &SessionContext) -> Spawn {
        let prompt = [
            ctx.resume_note.as_deref().unwrap_or_default(),
            RESUME_PROMPT,
        ]
        .concat();
        self.spawn(ctx, &["resume", id.as_str(), "-"], prompt, true)
    }
}

#[cfg(test)]
pub(crate) mod tests;
