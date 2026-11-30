//! `bosun hook` (#208): Claude Code's hooks of an interactive session, forwarded to the
//! daemon's `notify.hook`, and their entries in an identity's Claude user settings.
//!
//! ```text
//! bosun hook claude --identity <name> [--endpoint <endpoint>]   < hook payload
//! bosun hook install --identity <name> [--config <file>] [--endpoint <endpoint>]
//! bosun hook uninstall --identity <name> [--config <file>]
//! ```
//!
//! # `hook claude`
//!
//! Claude Code runs it on five events of a session a person runs in their own terminal, with
//! the event's JSON on standard input (at most 1 MiB is read; a larger payload is dropped
//! unread). It reduces the payload to which session, where, and what happened, and forwards
//! that to `notify.hook` with the operator token, all within 3 s:
//!
//! | Event | Forwarded as |
//! | --- | --- |
//! | `UserPromptSubmit` | `prompt`; dropped when the prompt starts with `<task-notification>`: a finished background task, not a person |
//! | `Notification` | `waiting`, `kind` = its `notification_type` (`unknown` when absent) |
//! | `PreToolUse` of `AskUserQuestion` | `waiting`, `kind` `question` (a dialog inside a turn is no `Stop`); every other tool is dropped |
//! | `Stop` | `stopped`, `background` = its `background_tasks` plus its one-shot (`recurring: false`) `session_crons`; an absent array counts 0 |
//! | `SessionStart` | `started`, `source` = its `source` (`startup`, `resume`, `clear`, `compact`, `fork`) |
//!
//! Every other event, and a payload without `session_id`, `transcript_path` or `cwd`, is
//! dropped. The prompt, the notification's message and title, a tool's input and the
//! assistant's last message are never forwarded: [`Reduced`] has no field for them. The daemon
//! owns the channels, the policy and the limits; the hook only reduces and forwards.
//!
//! Inside one of bosun's own runs (`BOSUN_ITEM` set in the environment) it forwards nothing.
//! A run's session does not load the user settings this hook is installed in
//! (`--setting-sources project`); this is the second guard.
//!
//! It always exits 0: a bad payload, a daemon that is down, a missing token, a refusal or a
//! timeout are all swallowed. Exit 2 would block the prompt or the end of the turn: a notifier
//! that can do that is worse than one that misses a message. It prints one thing only: when the
//! daemon answers a `started` with a `system_message` (the identity's unread Needs-you items),
//! one line `{"systemMessage": ...}`, which Claude Code shows the user. Never plain text: for
//! `SessionStart` and `UserPromptSubmit` Claude Code adds plain standard output to the model's
//! context, and the items are for the person, not the model. A timeout prints nothing.
//!
//! # `hook install` and `hook uninstall`
//!
//! Both edit `<claude_config_dir>/settings.json` of the identity (from the configuration) and
//! no other file: the identity's own Claude user settings, so a session is attributed to the
//! identity whose directory it runs under (#2). `install` adds one group per event, each with
//! one `async` command hook of timeout 10 s (`PreToolUse` with the matcher `AskUserQuestion`),
//! but `SessionStart`'s: synchronous, timeout 5 s, since an async hook's `systemMessage`
//! reaches the model on its next turn, not the user:
//!
//! ```text
//! "<this bosun's path>" hook claude --identity <name> [--endpoint "<endpoint>"]
//! ```
//!
//! `--endpoint` is written when `--endpoint` or `BOSUN_ENDPOINT` was set at install. The path is
//! the running `bosun`'s, `\` written as `/`, in double quotes, which `cmd` and `sh` both accept;
//! a path or endpoint holding `"` is refused. Which shell Claude Code runs a hook command in on
//! Windows is not verified here: check once by hand that a hook call arrives.
//!
//! A group is bosun's when its only hook's command contains ` hook claude --identity `. `install`
//! replaces bosun's groups in place (so a second install changes nothing, and one after a move
//! updates the path) and keeps every other group and key; `uninstall` removes bosun's groups
//! only, then an event left empty, then `hooks` left empty. A file that is not JSON, a root
//! that is not an object, or a `hooks` or event value of the wrong type is refused (exit 2) and
//! left unchanged. A missing file is `{}`. The first write copies the file to
//! `settings.json.bosun-backup` when no such copy exists; every write goes to
//! `settings.json.bosun-tmp`, then is renamed over the file. `serde_json` keeps no key order
//! here, so the keys come back sorted; the output says so.
//!
//! With `--format json` both print `{"file": ..., "events": [...]}`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bosun_api::{HookAnswer, HookParams, method};
use bosun_client::{Client, Endpoint};
use bosun_config::SystemProbe;
use clap::Subcommand;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{Failure, Format, Global, exit};

/// The variable every run of bosun's has in its environment (`bosun_git::ITEM_VAR`).
const ITEM_VAR: &str = "BOSUN_ITEM";

/// The most of a payload that is read.
const MAX_PAYLOAD: u64 = 1024 * 1024;

/// How long a forward may take, connection, token and call together.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(3);

/// What marks a hook command as bosun's.
const MARK: &str = " hook claude --identity ";

/// The events `install` writes, in its order.
pub(crate) const EVENTS: [&str; 5] = [
    "UserPromptSubmit",
    "Notification",
    "Stop",
    "PreToolUse",
    "SessionStart",
];

/// The settings file of a Claude configuration directory.
pub(crate) const SETTINGS: &str = "settings.json";

#[derive(Debug, Subcommand)]
pub(crate) enum HookCommand {
    /// Claude Code's hook: reads one event's payload from standard input and forwards it,
    /// reduced, to the daemon. Prints at most the daemon's message for the user, as JSON, and
    /// exits 0 whatever happens.
    Claude,
    /// Adds bosun's hook to the identity's Claude user settings (`<claude_config_dir>/settings.json`).
    #[command(after_help = crate::EXIT_CODES)]
    Install,
    /// Removes bosun's hook, and only it, from the identity's Claude user settings.
    #[command(after_help = crate::EXIT_CODES)]
    Uninstall,
}

/// A hook payload reduced to what the daemon takes: [`HookParams`] without `operator` and
/// `identity`. It has no field for a prompt, a message or a tool input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Reduced {
    pub(crate) session_id: String,
    pub(crate) transcript_path: String,
    pub(crate) cwd: String,
    pub(crate) event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    pub(crate) background: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
}

/// Reduces one hook payload; `None` for what is not forwarded.
pub(crate) fn reduce(payload: &Value) -> Option<Reduced> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str).map(str::to_owned);
    let (session_id, transcript_path, cwd) =
        (text("session_id")?, text("transcript_path")?, text("cwd")?);
    let mut source = None;
    let (event, kind, background) = match payload.get("hook_event_name")?.as_str()? {
        "UserPromptSubmit" => {
            let prompt = payload.get("prompt").and_then(Value::as_str).unwrap_or("");
            // Mutant `mutant_hook_task_notification_is_a_prompt` (#208): a finished background
            // task's notice counts as a person's prompt.
            if !bosun_mutant::mutant!("mutant_hook_task_notification_is_a_prompt")
                && prompt.trim_start().starts_with("<task-notification>")
            {
                return None;
            }
            ("prompt", None, 0)
        }
        "Notification" => (
            "waiting",
            Some(text("notification_type").unwrap_or_else(|| "unknown".to_owned())),
            0,
        ),
        "PreToolUse" => {
            if payload.get("tool_name").and_then(Value::as_str) != Some("AskUserQuestion") {
                return None;
            }
            ("waiting", Some("question".to_owned()), 0)
        }
        "Stop" => {
            let tasks = payload
                .get("background_tasks")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let one_shot = payload
                .get("session_crons")
                .and_then(Value::as_array)
                .map_or(0, |crons| {
                    crons
                        .iter()
                        .filter(|c| c.get("recurring").and_then(Value::as_bool) == Some(false))
                        .count()
                });
            // Mutant `mutant_hook_one_shot_crons_ignored` (#208): a one-shot wakeup does not
            // count as work in the background.
            let one_shot = if bosun_mutant::mutant!("mutant_hook_one_shot_crons_ignored") {
                0
            } else {
                one_shot
            };
            (
                "stopped",
                None,
                u32::try_from(tasks + one_shot).unwrap_or(u32::MAX),
            )
        }
        "SessionStart" => {
            source = Some(text("source").unwrap_or_else(|| "unknown".to_owned()));
            ("started", None, 0)
        }
        _ => return None,
    };
    Some(Reduced {
        session_id,
        transcript_path,
        cwd,
        event: event.to_owned(),
        kind,
        background,
        source,
    })
}

/// What a hook call did; for tests only, never printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing to forward, and why.
    Skipped(String),
    /// `notify.hook` answered.
    Sent(HookAnswer),
    /// The forward failed, and why.
    Failed(String),
}

/// One hook call: `payload` reduced and forwarded to the daemon at `endpoint` as `identity`.
/// `var` reads the environment.
pub(crate) async fn forward(
    payload: &str,
    identity: &str,
    endpoint: &Endpoint,
    var: &dyn Fn(&str) -> Option<String>,
) -> Outcome {
    // Mutant `mutant_hook_runs_in_bosun_session` (#208): a run's own session is forwarded.
    if !bosun_mutant::mutant!("mutant_hook_runs_in_bosun_session")
        && var(ITEM_VAR).is_some_and(|v| !v.is_empty())
    {
        return Outcome::Skipped("inside one of bosun's runs".to_owned());
    }
    let value: Value = match serde_json::from_str(payload) {
        Ok(value) => value,
        Err(e) => return Outcome::Skipped(format!("not JSON: {e}")),
    };
    let Some(reduced) = reduce(&value) else {
        return Outcome::Skipped("not an event that is forwarded".to_owned());
    };
    let send = async {
        let mut client = Client::connect(endpoint).await.map_err(|e| e.to_string())?;
        let operator = bosun_client::operator::read(endpoint)?;
        let params = HookParams {
            operator,
            identity: identity.to_owned(),
            session_id: reduced.session_id,
            transcript_path: reduced.transcript_path,
            cwd: reduced.cwd,
            event: reduced.event,
            kind: reduced.kind,
            background: reduced.background,
            source: reduced.source,
        };
        client
            .call::<method::NotifyHook>(&params)
            .await
            .map_err(|e| e.to_string())
    };
    match tokio::time::timeout(FORWARD_TIMEOUT, send).await {
        Ok(Ok(answer)) => Outcome::Sent(answer),
        Ok(Err(why)) => Outcome::Failed(why),
        Err(_) => Outcome::Failed("timed out".to_owned()),
    }
}

/// The exit code of a hook call: 0, whatever it did.
fn exit_code(outcome: &Outcome) -> u8 {
    // Mutant `mutant_hook_exits_nonzero_when_down` (#208): a failed forward exits 1, which
    // Claude Code shows the person, or with 2 would block their prompt.
    if bosun_mutant::mutant!("mutant_hook_exits_nonzero_when_down")
        && matches!(outcome, Outcome::Failed(_))
    {
        return exit::FAILED;
    }
    0
}

/// Writes what `outcome` has for the user to `stdout`: one line `{"systemMessage": ...}` when
/// the daemon answered one, else nothing. A failed write is swallowed.
fn print(outcome: &Outcome, stdout: &mut dyn Write) {
    let Outcome::Sent(HookAnswer {
        system_message: Some(message),
    }) = outcome
    else {
        return;
    };
    // Mutant `mutant_hook_start_prints_plain_text` (#208): the message is printed bare, which
    // Claude Code adds to the model's context instead of showing the user.
    let line = if bosun_mutant::mutant!("mutant_hook_start_prints_plain_text") {
        message.clone()
    } else {
        json!({"systemMessage": message}).to_string()
    };
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// `hook claude` as `main` runs it: reads at most [`MAX_PAYLOAD`] of `input`, forwards it,
/// writes at most the answer's `systemMessage` line to `stdout` (and nothing anywhere else)
/// and returns the exit code with the outcome.
pub(crate) async fn claude(
    input: &mut dyn Read,
    identity: Option<&str>,
    endpoint: Option<&str>,
    var: &dyn Fn(&str) -> Option<String>,
    stdout: &mut dyn Write,
) -> (Outcome, u8) {
    let outcome = claude_outcome(input, identity, endpoint, var).await;
    print(&outcome, stdout);
    let code = exit_code(&outcome);
    (outcome, code)
}

async fn claude_outcome(
    input: &mut dyn Read,
    identity: Option<&str>,
    endpoint: Option<&str>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Outcome {
    let Some(identity) = identity.filter(|i| !i.is_empty()) else {
        return Outcome::Skipped("no --identity".to_owned());
    };
    let mut bytes = Vec::new();
    if let Err(e) = input.take(MAX_PAYLOAD + 1).read_to_end(&mut bytes) {
        return Outcome::Skipped(format!("cannot read the payload: {e}"));
    }
    if bytes.len() as u64 > MAX_PAYLOAD {
        return Outcome::Skipped("the payload is larger than 1 MiB".to_owned());
    }
    let Ok(payload) = String::from_utf8(bytes) else {
        return Outcome::Skipped("the payload is not UTF-8".to_owned());
    };
    let endpoint = match endpoint {
        Some(name) => Endpoint::new(name),
        None => match Endpoint::resolve() {
            Ok(endpoint) => endpoint,
            Err(e) => return Outcome::Failed(e),
        },
    };
    forward(&payload, identity, &endpoint, var).await
}

/// One bosun hook entry: `command` run in the background, for at most 10 s.
fn entry(command: &str) -> Value {
    json!({"type": "command", "command": command, "async": true, "timeout": 10})
}

/// The group `install` writes for `event`. `SessionStart`'s runs synchronously, for at most
/// 5 s: an async hook's `systemMessage` would go to the model, not the user.
fn group(event: &str, command: &str) -> Value {
    match event {
        "PreToolUse" => json!({"matcher": "AskUserQuestion", "hooks": [entry(command)]}),
        "SessionStart" => {
            json!({"hooks": [{"type": "command", "command": command, "timeout": 5}]})
        }
        _ => json!({"hooks": [entry(command)]}),
    }
}

/// The command of a group that is bosun's: its only hook's command, when that names
/// [`MARK`].
pub(crate) fn bosun_command(group: &Value) -> Option<&str> {
    let hooks = group.get("hooks")?.as_array()?;
    let [hook] = hooks.as_slice() else {
        return None;
    };
    hook.get("command")?.as_str().filter(|c| c.contains(MARK))
}

/// The identity a bosun hook command names.
pub(crate) fn command_identity(command: &str) -> Option<&str> {
    let (_, rest) = command.split_once(MARK)?;
    rest.split_whitespace().next()
}

/// The quoted path at the head of a bosun hook command.
pub(crate) fn command_path(command: &str) -> Option<&str> {
    let rest = command.strip_prefix('"')?;
    rest.split_once('"').map(|(path, _)| path)
}

/// The settings' `hooks` object, checked: `Err` when the root is not an object, or `hooks` or
/// one of its events has the wrong type.
fn hooks_of(settings: &mut Value) -> Result<&mut Map<String, Value>, String> {
    let root = settings
        .as_object_mut()
        .ok_or("the settings are not a JSON object")?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let hooks = hooks
        .as_object_mut()
        .ok_or("`hooks` in the settings is not an object")?;
    for (event, groups) in hooks.iter() {
        if !groups.is_array() {
            return Err(format!("`hooks.{event}` in the settings is not an array"));
        }
    }
    Ok(hooks)
}

/// Adds bosun's groups, running `command`, to `settings`; every other group and key is kept.
pub(crate) fn install(mut settings: Value, command: &str) -> Result<Value, String> {
    let hooks = hooks_of(&mut settings)?;
    // Mutant `mutant_hook_install_drops_other_hooks` (#208): the user's own hooks are lost.
    if bosun_mutant::mutant!("mutant_hook_install_drops_other_hooks") {
        hooks.clear();
    }
    for event in EVENTS {
        let groups = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Value::Array(groups) = groups else {
            unreachable!("checked by hooks_of");
        };
        let mut placed = false;
        groups.retain_mut(|g| {
            if bosun_command(g).is_none() {
                return true;
            }
            if placed {
                return false;
            }
            *g = group(event, command);
            placed = true;
            true
        });
        if !placed {
            groups.push(group(event, command));
        }
    }
    Ok(settings)
}

/// Removes bosun's groups from `settings`, then each event left empty, then `hooks` left
/// empty.
pub(crate) fn uninstall(mut settings: Value) -> Result<Value, String> {
    let hooks = hooks_of(&mut settings)?;
    // Mutant `mutant_hook_uninstall_removes_others` (#208): bosun's events go whole, with the
    // user's own groups in them.
    if bosun_mutant::mutant!("mutant_hook_uninstall_removes_others") {
        for event in EVENTS {
            hooks.remove(event);
        }
    }
    hooks.retain(|_, groups| {
        let Value::Array(groups) = groups else {
            return true;
        };
        let before = groups.len();
        groups.retain(|g| bosun_command(g).is_none());
        before == 0 || !groups.is_empty()
    });
    let empty = hooks.is_empty();
    if empty && let Some(root) = settings.as_object_mut() {
        root.remove("hooks");
    }
    Ok(settings)
}

/// The events of `settings` that have a bosun group.
pub(crate) fn installed_events(settings: &Value) -> Vec<String> {
    let Some(hooks) = settings.get("hooks").and_then(Value::as_object) else {
        return Vec::new();
    };
    hooks
        .iter()
        .filter(|(_, groups)| {
            groups
                .as_array()
                .is_some_and(|g| g.iter().any(|g| bosun_command(g).is_some()))
        })
        .map(|(event, _)| event.clone())
        .collect()
}

/// The commands of bosun's groups in `settings`.
pub(crate) fn installed_commands(settings: &Value) -> Vec<String> {
    let Some(hooks) = settings.get("hooks").and_then(Value::as_object) else {
        return Vec::new();
    };
    hooks
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(bosun_command)
        .map(str::to_owned)
        .collect()
}

/// What an edit of a settings file did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edited {
    pub(crate) file: PathBuf,
    /// The events that had a bosun group before (`uninstall`) or have one after (`install`).
    pub(crate) events: Vec<String>,
    /// Whether the file was written.
    pub(crate) written: bool,
}

fn sibling(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Applies `change` to the settings `file`: a missing file is `{}`; one that is not JSON, or
/// that `change` refuses, is left unchanged (exit 2). Writes only on a change: a backup first
/// when none exists, then the temporary file, then the rename.
pub(crate) fn edit(
    file: &Path,
    change: impl FnOnce(Value) -> Result<Value, String>,
    install: bool,
) -> Result<Edited, Failure> {
    let usage = |why: String| Failure::new(exit::USAGE, format!("{}: {why}", file.display()));
    let (before, exists) = match std::fs::read_to_string(file) {
        Ok(text) => (
            serde_json::from_str::<Value>(&text)
                .map_err(|e| usage(format!("not valid JSON ({e}); nothing was changed")))?,
            true,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (json!({}), false),
        Err(e) => return Err(usage(format!("cannot read it: {e}"))),
    };
    let after =
        change(before.clone()).map_err(|why| usage(format!("{why}; nothing was changed")))?;
    let events = if install {
        installed_events(&after)
    } else {
        installed_events(&before)
    };
    let edited = Edited {
        file: file.to_owned(),
        events,
        written: after != before,
    };
    if !edited.written {
        return Ok(edited);
    }
    let failed = |what: &str, path: &Path, e: std::io::Error| {
        Failure::new(exit::FAILED, format!("{what} {}: {e}", path.display()))
    };
    let backup = sibling(file, ".bosun-backup");
    if exists && !backup.exists() {
        std::fs::copy(file, &backup).map_err(|e| failed("cannot back up to", &backup, e))?;
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| failed("cannot create", dir, e))?;
    }
    let tmp = sibling(file, ".bosun-tmp");
    let mut text = serde_json::to_string_pretty(&after).unwrap_or_default();
    text.push('\n');
    std::fs::write(&tmp, text).map_err(|e| failed("cannot write", &tmp, e))?;
    std::fs::rename(&tmp, file).map_err(|e| failed("cannot replace", file, e))?;
    Ok(edited)
}

/// The hook command `install` writes: `exe` with `/` for `\`, quoted, and the endpoint when
/// one was set.
pub(crate) fn command_for(
    exe: &Path,
    identity: &str,
    endpoint: Option<&str>,
) -> Result<String, Failure> {
    let path = exe.to_string_lossy().replace('\\', "/");
    for (what, text) in [
        ("the path of bosun", Some(path.as_str())),
        ("the endpoint", endpoint),
    ] {
        if let Some(text) = text
            && text.contains('"')
        {
            return Err(Failure::new(
                exit::USAGE,
                format!("{what} {text:?} holds a `\"`, which the hook command cannot quote"),
            ));
        }
    }
    if identity.is_empty() || identity.contains(|c: char| c == '"' || c.is_whitespace()) {
        return Err(Failure::new(
            exit::USAGE,
            format!("the identity {identity:?} cannot be named in a hook command"),
        ));
    }
    let mut command = format!("\"{path}\" hook claude --identity {identity}");
    if let Some(endpoint) = endpoint {
        command = format!("{command} --endpoint \"{endpoint}\"");
    }
    Ok(command)
}

/// The identity's settings file, from the configuration.
fn settings_file(global: &Global, identity: &str) -> Result<PathBuf, Failure> {
    let path = global
        .config
        .clone()
        .or_else(bosun_config::default_path)
        .ok_or_else(|| {
            Failure::new(
                exit::CONFIG,
                "no configuration file: pass --config or set BOSUN_CONFIG",
            )
        })?;
    let config = bosun_config::load(&path, &SystemProbe::new())
        .map_err(|e| Failure::new(exit::CONFIG, format!("{}: {e}", path.display())))?;
    let found = config.identities.get(identity).ok_or_else(|| {
        Failure::new(
            exit::USAGE,
            format!("{}: no identity named {identity:?}", path.display()),
        )
    })?;
    Ok(found.claude_config_dir.join(SETTINGS))
}

fn render(global: &Global, edited: &Edited, done: &str) -> String {
    match global.format {
        Format::Json => {
            let mut text = serde_json::to_string_pretty(&json!({
                "file": edited.file.display().to_string(),
                "events": edited.events,
            }))
            .unwrap_or_default();
            text.push('\n');
            text
        }
        Format::Text | Format::Md => {
            let file = edited.file.display();
            let events = if edited.events.is_empty() {
                "none".to_owned()
            } else {
                edited.events.join(", ")
            };
            if edited.written {
                format!(
                    "{done} {file} (keys re-sorted; a backup is at {file}.bosun-backup)\n\
                     events: {events}\n"
                )
            } else {
                format!("{done} {file} (already so; the file is unchanged)\nevents: {events}\n")
            }
        }
    }
}

/// `hook install` and `hook uninstall`; `hook claude` is run by `main` itself.
pub(crate) fn run(global: &Global, command: &HookCommand) -> Result<String, Failure> {
    let identity = || {
        global.identity.clone().ok_or_else(|| {
            Failure::new(
                exit::USAGE,
                "--identity is required: whose settings to edit",
            )
        })
    };
    match command {
        HookCommand::Claude => Ok(String::new()),
        HookCommand::Install => {
            let identity = identity()?;
            let file = settings_file(global, &identity)?;
            let exe = std::env::current_exe().map_err(|e| {
                Failure::new(exit::FAILED, format!("cannot name this bosun's path: {e}"))
            })?;
            let endpoint = global.endpoint.clone().or_else(|| {
                std::env::var(bosun_client::endpoint::ENV)
                    .ok()
                    .filter(|v| !v.is_empty())
            });
            let command = command_for(&exe, &identity, endpoint.as_deref())?;
            let edited = edit(&file, |s| install(s, &command), true)?;
            Ok(render(global, &edited, "installed in"))
        }
        HookCommand::Uninstall => {
            let identity = identity()?;
            let file = settings_file(global, &identity)?;
            let edited = edit(&file, uninstall, false)?;
            Ok(render(global, &edited, "removed from"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn no_var(_: &str) -> Option<String> {
        None
    }

    fn base(event: &str) -> Value {
        json!({
            "session_id": "s-1",
            "transcript_path": "/fixture/claude/projects/p/s-1.jsonl",
            "cwd": "/fixture/repo",
            "permission_mode": "default",
            "hook_event_name": event,
        })
    }

    fn with(event: &str, more: Value) -> Value {
        let mut value = base(event);
        if let (Value::Object(map), Value::Object(more)) = (&mut value, more) {
            map.extend(more);
        }
        value
    }

    const SECRET_PROMPT: &str = "the secret prompt text";
    const SECRET_MESSAGE: &str = "the secret notification message";
    const SECRET_LAST: &str = "the secret last assistant message";

    #[test]
    fn reduce_maps_each_event_and_drops_what_is_not_a_person() {
        type Expected = Option<(&'static str, Option<&'static str>, u32)>;
        let cases: Vec<(Value, Expected)> = vec![
            (
                with("UserPromptSubmit", json!({"prompt": SECRET_PROMPT})),
                Some(("prompt", None, 0)),
            ),
            (
                with(
                    "UserPromptSubmit",
                    json!({"prompt": format!("  <task-notification>{SECRET_PROMPT}</task-notification>")}),
                ),
                None,
            ),
            (
                with(
                    "Notification",
                    json!({"message": SECRET_MESSAGE, "title": SECRET_MESSAGE,
                           "notification_type": "permission_prompt"}),
                ),
                Some(("waiting", Some("permission_prompt"), 0)),
            ),
            (
                with("Notification", json!({"message": SECRET_MESSAGE})),
                Some(("waiting", Some("unknown"), 0)),
            ),
            (
                with(
                    "PreToolUse",
                    json!({"tool_name": "AskUserQuestion",
                           "tool_input": {"questions": [SECRET_PROMPT]}}),
                ),
                Some(("waiting", Some("question"), 0)),
            ),
            (
                with(
                    "PreToolUse",
                    json!({"tool_name": "Bash", "tool_input": {"command": SECRET_PROMPT}}),
                ),
                None,
            ),
            (
                with(
                    "Stop",
                    json!({"stop_hook_active": false, "last_assistant_message": SECRET_LAST,
                           "background_tasks": [{"id": "t1"}],
                           "session_crons": [{"id": "c1", "recurring": false}]}),
                ),
                Some(("stopped", None, 2)),
            ),
            (
                with(
                    "Stop",
                    json!({"last_assistant_message": SECRET_LAST, "background_tasks": [],
                           "session_crons": [{"id": "c2", "recurring": true}]}),
                ),
                Some(("stopped", None, 0)),
            ),
            (
                with("Stop", json!({"last_assistant_message": SECRET_LAST})),
                Some(("stopped", None, 0)),
            ),
            (
                with("SessionStart", json!({"source": "startup"})),
                Some(("started", None, 0)),
            ),
            (
                json!({"hook_event_name": "Stop", "session_id": "s", "cwd": "/fixture"}),
                None,
            ),
            (with("Stop", json!({"cwd": 7})), None),
        ];
        for (payload, expected) in cases {
            let reduced = reduce(&payload);
            match (&reduced, expected) {
                (None, None) => {}
                (Some(r), Some((event, kind, background))) => {
                    assert_eq!(r.event, event, "{payload}");
                    assert_eq!(r.kind.as_deref(), kind, "{payload}");
                    assert_eq!(r.background, background, "{payload}");
                    let source = (event == "started").then(|| "startup".to_owned());
                    assert_eq!(r.source, source, "{payload}");
                    assert_eq!(r.session_id, "s-1");
                    assert_eq!(r.cwd, "/fixture/repo");
                    assert_eq!(r.transcript_path, "/fixture/claude/projects/p/s-1.jsonl");
                    let text = serde_json::to_string(r).unwrap();
                    for secret in [SECRET_PROMPT, SECRET_MESSAGE, SECRET_LAST] {
                        assert!(!text.contains(secret), "{text}");
                    }
                }
                _ => panic!("{payload}: {reduced:?}, expected {expected:?}"),
            }
        }
    }

    /// An endpoint nobody listens at, never the default one.
    fn nowhere(dir: &Path) -> Endpoint {
        if cfg!(windows) {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            Endpoint::new(format!(
                r"\\.\pipe\bosun-hook-test-{}-{nanos}",
                std::process::id()
            ))
        } else {
            Endpoint::new(dir.join("nobody.sock"))
        }
    }

    #[tokio::test]
    async fn a_hook_call_inside_a_bosun_run_forwards_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let payload = with("Stop", json!({})).to_string();
        let in_run = |name: &str| (name == "BOSUN_ITEM").then(|| "demo#3".to_owned());
        let outcome = forward(&payload, "test", &nowhere(dir.path()), &in_run).await;
        assert!(matches!(outcome, Outcome::Skipped(_)), "{outcome:?}");
        // Outside a run the same call is tried, and fails at the endpoint.
        let outcome = forward(&payload, "test", &nowhere(dir.path()), &no_var).await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_hook_call_prints_nothing_and_exits_zero_when_the_daemon_is_down() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = nowhere(dir.path());
        let payload = with("Notification", json!({"notification_type": "idle_prompt"}));
        let started = Instant::now();
        let outcome = forward(&payload.to_string(), "test", &endpoint, &no_var).await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(4));

        let name = endpoint.to_string();
        for input in [payload.to_string(), "not json".to_owned(), String::new()] {
            let mut stdout = Vec::new();
            let started = Instant::now();
            let (outcome, code) = claude(
                &mut input.as_bytes(),
                Some("test"),
                Some(&name),
                &no_var,
                &mut stdout,
            )
            .await;
            assert!(started.elapsed() < Duration::from_secs(4));
            assert_eq!(code, 0, "{input}: {outcome:?}");
            assert_eq!(stdout, b"", "{input}");
        }
        // A payload over 1 MiB is dropped unread.
        let big = vec![b' '; usize::try_from(MAX_PAYLOAD).unwrap() + 10];
        let mut stdout = Vec::new();
        let (outcome, code) = claude(
            &mut big.as_slice(),
            Some("test"),
            Some(&name),
            &no_var,
            &mut stdout,
        )
        .await;
        assert!(matches!(outcome, Outcome::Skipped(_)), "{outcome:?}");
        assert_eq!(code, 0);
        assert_eq!(stdout, b"");
    }

    #[test]
    fn a_session_start_answer_is_printed_as_a_system_message() {
        let message = "bosun test: 1 item(s) need you: demo#4 (lint)";
        let mut stdout = Vec::new();
        print(
            &Outcome::Sent(HookAnswer {
                system_message: Some(message.to_owned()),
            }),
            &mut stdout,
        );
        let text = String::from_utf8(stdout).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text:?}");
        assert!(text.ends_with('\n'), "{text:?}");
        let value: Value = serde_json::from_str(lines[0]).expect(&text);
        assert_eq!(value, json!({"systemMessage": message}));

        for quiet in [
            Outcome::Sent(HookAnswer::default()),
            Outcome::Failed("timed out".to_owned()),
            Outcome::Skipped("not an event that is forwarded".to_owned()),
        ] {
            let mut stdout = Vec::new();
            print(&quiet, &mut stdout);
            assert_eq!(stdout, b"", "{quiet:?}");
        }
    }

    const CMD: &str = "\"C:/fixture/bin/bosun.exe\" hook claude --identity test";
    const MOVED: &str = "\"/fixture/other/bosun\" hook claude --identity test";

    fn users() -> Value {
        json!({
            "cleanupPeriodDays": 90,
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "my-stop.sh"}]}],
                "PreToolUse": [{"matcher": "Bash",
                                "hooks": [{"type": "command", "command": "my-bash-guard"}]}],
            },
        })
    }

    fn bosun_groups(settings: &Value) -> usize {
        settings["hooks"].as_object().map_or(0, |h| {
            h.values()
                .flat_map(|g| g.as_array().unwrap())
                .filter(|g| bosun_command(g).is_some())
                .count()
        })
    }

    fn keeps_the_users(settings: &Value) {
        assert_eq!(settings["cleanupPeriodDays"], 90, "{settings}");
        let stop = settings["hooks"]["Stop"].as_array().unwrap();
        assert!(
            stop.iter()
                .any(|g| g["hooks"][0]["command"] == "my-stop.sh"),
            "{settings}"
        );
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert!(
            pre.iter()
                .any(|g| g["matcher"] == "Bash" && g["hooks"][0]["command"] == "my-bash-guard"),
            "{settings}"
        );
    }

    #[test]
    fn install_keeps_the_users_hooks_and_is_idempotent() {
        let once = install(users(), CMD).unwrap();
        keeps_the_users(&once);
        assert_eq!(bosun_groups(&once), 5, "{once}");
        for event in EVENTS {
            let groups = once["hooks"][event].as_array().unwrap();
            let ours: Vec<_> = groups
                .iter()
                .filter(|g| bosun_command(g).is_some())
                .collect();
            assert_eq!(ours.len(), 1, "{event}: {once}");
            let hook = &ours[0]["hooks"][0];
            assert_eq!(hook["command"], CMD);
            assert_eq!(hook["type"], "command");
            if event == "SessionStart" {
                // Synchronous: its `systemMessage` is for the user, now.
                assert_eq!(hook.get("async"), None, "{once}");
                assert_eq!(hook["timeout"], 5);
            } else {
                assert_eq!(hook["async"], true);
                assert_eq!(hook["timeout"], 10);
            }
            if event == "PreToolUse" {
                assert_eq!(ours[0]["matcher"], "AskUserQuestion");
            }
        }
        let twice = install(once.clone(), CMD).unwrap();
        assert_eq!(twice, once);
        let moved = install(twice, MOVED).unwrap();
        keeps_the_users(&moved);
        assert_eq!(bosun_groups(&moved), 5, "{moved}");
        assert_eq!(installed_commands(&moved), vec![MOVED; 5]);
        assert_eq!(installed_events(&moved).len(), 5);
        // An install of the four events before `SessionStart` gains it.
        let mut four = once.clone();
        four["hooks"]
            .as_object_mut()
            .unwrap()
            .remove("SessionStart");
        assert_eq!(install(four, CMD).unwrap(), once);

        // On a file: the backup is the user's file, the keys are kept.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SETTINGS);
        std::fs::write(&file, users().to_string()).unwrap();
        let edited = edit(&file, |s| install(s, CMD), true).unwrap();
        assert!(edited.written);
        assert_eq!(edited.events.len(), 5);
        let backup = dir.path().join("settings.json.bosun-backup");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&backup).unwrap()).unwrap();
        assert_eq!(saved, users());
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written, once);
        assert!(!dir.path().join("settings.json.bosun-tmp").exists());
        let again = edit(&file, |s| install(s, CMD), true).unwrap();
        assert!(!again.written);
        // A missing file is `{}`, and has no backup.
        let fresh = dir.path().join("fresh").join(SETTINGS);
        edit(&fresh, |s| install(s, CMD), true).unwrap();
        assert!(
            !dir.path()
                .join("fresh")
                .join("settings.json.bosun-backup")
                .exists()
        );
    }

    #[test]
    fn uninstall_removes_only_bosuns_entries() {
        let installed = install(users(), CMD).unwrap();
        let removed = uninstall(installed).unwrap();
        keeps_the_users(&removed);
        assert_eq!(bosun_groups(&removed), 0, "{removed}");
        assert_eq!(removed, users());
        // Events and `hooks` left empty go too.
        let alone = uninstall(install(json!({"model": "x"}), CMD).unwrap()).unwrap();
        assert_eq!(alone, json!({"model": "x"}));
        // Nothing of bosun's: unchanged.
        assert_eq!(uninstall(users()).unwrap(), users());
        assert_eq!(uninstall(json!({})).unwrap(), json!({}));
        // The command's text check: a user's group that merely mentions bosun stays.
        let theirs = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "x hook claude --identity a"},
            {"type": "command", "command": "mine"}]}]}});
        assert_eq!(uninstall(theirs.clone()).unwrap(), theirs);
    }

    #[test]
    fn an_invalid_settings_file_is_left_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SETTINGS);
        for bad in [
            "{ not json",
            "[]",
            r#"{"hooks": []}"#,
            r#"{"hooks": {"Stop": {"hooks": []}}}"#,
        ] {
            std::fs::write(&file, bad).unwrap();
            for install_it in [true, false] {
                let result = if install_it {
                    edit(&file, |s| install(s, CMD), true)
                } else {
                    edit(&file, uninstall, false)
                };
                let failure = result.expect_err(bad);
                assert_eq!(failure.code, exit::USAGE, "{bad}");
                assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);
                assert!(!dir.path().join("settings.json.bosun-backup").exists());
                assert!(!dir.path().join("settings.json.bosun-tmp").exists());
            }
        }
        assert!(install(json!(3), CMD).is_err());
        assert!(uninstall(json!("x")).is_err());
    }

    #[test]
    fn the_hook_command_quotes_the_path_and_refuses_a_quote() {
        let exe = Path::new(r"C:\Program Files\bosun\bosun.exe");
        assert_eq!(
            command_for(exe, "work", None).unwrap(),
            "\"C:/Program Files/bosun/bosun.exe\" hook claude --identity work"
        );
        let with_endpoint = command_for(exe, "work", Some(r"\\.\pipe\bosun-test")).unwrap();
        assert!(with_endpoint.ends_with(" --endpoint \"\\\\.\\pipe\\bosun-test\""));
        assert_eq!(command_identity(&with_endpoint), Some("work"));
        assert_eq!(
            command_path(&with_endpoint),
            Some("C:/Program Files/bosun/bosun.exe")
        );
        assert_eq!(
            command_for(Path::new("/a\"b/bosun"), "work", None)
                .unwrap_err()
                .code,
            exit::USAGE
        );
        assert_eq!(
            command_for(exe, "work", Some("x\"y")).unwrap_err().code,
            exit::USAGE
        );
    }
}
