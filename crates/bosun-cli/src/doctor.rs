//! `bosun doctor` (#4, #28): checks what the daemon needs, with the daemon up or down.
//!
//! It reads the configuration through `bosun-config` and asks the OS; the daemon is asked
//! `hello`, then `doctor.probe` of each identity for `daemon_gh`, then `ingest.status` of each
//! identity for `ingest_format`, then `status.overview` of
//! each identity for `served_config`, then `notify.channel.list` of each identity for `notify`.
//! Each check is `ok`,
//! `warn`, `fail` or `skip` (it could not run because an earlier check failed), and each
//! warning and failure carries a fix.
//!
//! | Check | Fails or warns when |
//! | --- | --- |
//! | `config` | the configuration file is missing, malformed or invalid (fail) |
//! | `identity` | `--identity` names an identity the configuration does not have (fail) |
//! | `claude_config_dir` | an identity's Claude configuration directory does not exist (fail) |
//! | `retention` | Claude Code deletes transcripts (`cleanupPeriodDays` of the directory's `settings.json`, 30 when absent) sooner than `retention.reingest_window` (warn, #3) |
//! | `notify_hook` | per identity, from `<claude_config_dir>/settings.json` (`bosun hook install`, #208): ok `installed (...)` naming the events, or ok `not installed` (the hook is optional); warn when only some of the four events have bosun's group, when its command names another `--identity` (the daemon would refuse every call: the transcripts lie under this identity's directory), when the quoted path in its command does not exist, or when the file is not valid JSON |
//! | `database_disk` | an identity's database directory is on a network or synced disk (fail) |
//! | `stop_hook` | a repository's `.claude/settings.json` or `.claude/settings.local.json` still has a `hooks.Stop` entry, left over from an in-repository loop (warn, #75); either file is not valid JSON (warn) |
//! | `auto_memory` | never; names a repository's auto memory directory under its identity's Claude configuration directory when it exists, for review (#135) |
//! | `git` | `git` is not on the `PATH` the daemon gets (fail) |
//! | `sh` | the verdict shell (D4 of #7: `sh` of the Git installation on Windows, or a repository's `verdict.shell`) is not found (fail; warn when no repository has a queue) |
//! | `claude` | the agent CLI is not on the daemon's `PATH` (fail; warn when no repository has a queue) |
//! | `gh` | `gh` is not on the daemon's `PATH` (fail when a repository has a queue or an identity a `github_login`, else warn) |
//! | `github_login` | an identity's `gh` (its `gh_config_dir`) is not logged in, or answers as another login than `github_login` (fail) |
//! | `codex` | an identity runs Codex (it names a `codex_home` or has a preset of provider `codex`) and `codex` is not on the daemon's `PATH` (fail); no Codex check runs when no identity runs Codex |
//! | `codex_version` | `codex --version` names another version than the one bosun is tested with, `0.172.0` (#299), or does not answer (warn) |
//! | `codex_home` | per Codex identity: its `codex_home` is not set, is not a directory, or holds no `auth.json` (fail; fix `CODEX_HOME=<dir> codex login`). Two identities naming one `codex_home` is already the `config` check's failure (#2) |
//! | `codex_sandbox` | per Codex identity: a sandboxed command under its `CODEX_HOME` fails or times out (warn, with one-time sandbox setup guidance on Windows) |
//! | `codex_reads` | per Codex identity: credentials or another identity's database lie outside the Windows user profile, or the sandbox's reads are unmeasured (warn) |
//! | `codex_sandbox_tool` | per Codex identity and program: `git`, `cargo` or a name in `identity.<name>.codex_probe` fails or times out when run with `--version` inside the sandbox (warn) |
//! | `registration` | no logon registration (fail); its daemon is missing (fail); it is not loaded or enabled (warn) |
//! | `endpoint` | nothing listens at the endpoint (fail) |
//! | `endpoint_acl` | Unix: the socket's mode is not 0600 (fail). Windows: skipped, see below |
//! | `daemon` | the daemon does not answer `hello`, or speaks another API version (fail) |
//! | `daemon_gh` | the daemon cannot start its `gh` (`doctor.probe` of each identity, run in the daemon's own process: fail, #131); the daemon does not know `doctor.probe` (warn); skipped when the daemon did not answer |
//! | `ingest_format` | more than 1% of an identity's usage-bearing transcript lines billed nothing, or more than 1% of its lines are of record types the parser does not know (`ingest.status`, #6): the provider's transcript format may have moved under the parser (warn); ok with the counts, or `nothing counted yet`; skipped when the daemon did not answer |
//! | `served_config` | the configuration differs from what the daemon serves (`status.overview` of each identity) in a way that waits for the next daemon start: a repository added, removed, moved to another identity, or with another `path` or queue (its kind or `queue_source`); an identity the daemon does not serve (warn, #186); skipped when the daemon did not answer |
//! | `notify` | per channel of the identity (`notify.channel.list`, #9): ok naming the channel, its kind and `secret present`; fail when its secret is missing from the OS credential store (fix: remove it and add it again); ok `no channels` when there is none; never a secret's value; warn when the daemon does not know the method; skipped when the daemon did not answer |
//! | `log` | never fails: names the daemon's log file (`bosun_client::log`, #137), ok when it exists, skipped when the daemon has not written it yet |
//!
//! The per-identity checks carry the identity's name. The `PATH` the daemon gets is the one
//! the registration sets on macOS and Linux; on Windows, and with no registration, it is the
//! `PATH` `bosun doctor` runs with, which approximates the environment the logon task gets.
//!
//! The tool checks (#71) look on that same `PATH`: a tool missing there is missing for the
//! daemon, and its check fails, so `bosun doctor` exits 7 naming it. `github_login` runs
//! `gh api graphql` for the viewer's login, as the GitHub transport does (D5 of #7), under the
//! identity's `GH_CONFIG_DIR` and with every token variable removed, so only the identity's
//! own login answers.
//!
//! On Windows `endpoint_acl` is skipped: reading a pipe's DACL takes a handle to it, which
//! connects to one of the daemon's instances, and a client has no `unsafe` to read it with
//! (#12). The daemon itself creates every instance with a DACL of one entry, for its user, and
//! refuses to listen when the DACL it reads back differs (#71).
//!
//! `stop_hook` runs for each configured repository (of `--identity` only, when given) and names
//! the repository in its detail. A stop hook that refuses the end of a turn would keep every
//! headless session the daemon spawns from exiting; `docs/migration.md` says what to remove.
//!
//! `auto_memory` also runs for each configured repository. Sessions bosun spawned before #135
//! ran with Claude Code's auto memory on, under the identity's `CLAUDE_CONFIG_DIR`, and may
//! have written into `<config>/projects/<project>/memory/`, which every later session loads. The
//! files there cannot be told apart from the user's own interactive sessions' (a memory file
//! names no session), so the check names the directory and leaves the review to the user.
//!
//! The configuration is validated without the disk probe, so that a database on a network disk
//! is reported by `database_disk` and not as an invalid file.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use std::collections::{BTreeMap, BTreeSet};

use bosun_api::rpc::code;
use bosun_api::{
    Channels, IdentityParams, IngestStatus, Method, ProbeResult, RepoOverview, method,
};
use bosun_client::{Client, Endpoint, Error};
use bosun_config::{Config, Disk, DiskProbe, Queue, SystemProbe, tools};
use serde::Serialize;

use crate::hook;
use crate::install::{self, Platform};

/// Claude Code's `cleanupPeriodDays` when its settings do not set it.
pub(crate) const DEFAULT_CLEANUP_PERIOD_DAYS: u64 = 30;

/// The outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Ok,
    Warn,
    Fail,
    Skip,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "FAIL",
            Self::Skip => "skip",
        }
    }
}

/// One check and its outcome.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Check {
    #[serde(rename = "check")]
    pub(crate) name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<String>,
    pub(crate) status: Status,
    pub(crate) detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fix: Option<String>,
}

impl Check {
    fn new(check: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name: check,
            identity: None,
            status,
            detail: detail.into(),
            fix: None,
        }
    }

    fn ok(check: &'static str, detail: impl Into<String>) -> Self {
        Self::new(check, Status::Ok, detail)
    }

    fn fail(check: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(check, Status::Fail, detail).fix(fix)
    }

    fn warn(check: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(check, Status::Warn, detail).fix(fix)
    }

    fn skip(check: &'static str, detail: impl Into<String>) -> Self {
        Self::new(check, Status::Skip, detail)
    }

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    fn of(mut self, identity: &str) -> Self {
        self.identity = Some(identity.to_owned());
        self
    }
}

/// What `bosun doctor` looks at.
#[derive(Debug)]
pub(crate) struct Inputs {
    /// The configuration file, when one is named.
    pub(crate) config: Option<PathBuf>,
    /// Only this identity, when given.
    pub(crate) identity: Option<String>,
    /// The endpoint, or why it has no name.
    pub(crate) endpoint: Result<Endpoint, String>,
    /// The registration's name.
    pub(crate) name: String,
}

/// Validation without the disk probe: `database_disk` reports the disk.
struct NoProbe;

impl DiskProbe for NoProbe {
    fn probe(&self, _: &Path) -> Disk {
        Disk::Local
    }
}

/// Runs every check, in the order of the table above.
pub(crate) async fn run(inputs: &Inputs) -> Vec<Check> {
    let mut checks = Vec::new();
    let config = config(inputs, &mut checks);
    if let Some(config) = &config {
        identities(inputs, config, &mut checks);
        // Mutant `mutant_doctor_skip_stop_hook` (#75): repositories are not looked at.
        if !bosun_mutant::mutant!("mutant_doctor_skip_stop_hook") {
            repositories(inputs, config, &mut checks);
        }
    }

    let platform = Platform::host();
    let registration = match &platform {
        Ok(platform) => Some(install::query(*platform, &inputs.name)),
        Err(_) => None,
    };
    let registered_path = registration
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .and_then(Option::as_ref)
        .and_then(|r| r.path_var.clone());
    let path = DaemonPath::new(registered_path);
    checks.push(git(&path));
    // Mutant `mutant_doctor_skip_tool_paths` (#71): only `git` is looked for.
    if !bosun_mutant::mutant!("mutant_doctor_skip_tool_paths") {
        let gh = tool_paths(config.as_ref(), &path, &mut checks);
        if let (Some(config), Some(gh)) = (&config, gh) {
            logins(inputs, config, &gh, &path, &mut checks);
        }
    }
    if let Some(config) = &config {
        let profile = if cfg!(windows) {
            std::env::var_os("USERPROFILE").map(PathBuf::from)
        } else {
            None
        };
        checks.extend(codex(
            config,
            inputs.identity.as_deref(),
            &path,
            profile.as_deref(),
            SANDBOX_PROBE_LIMIT,
        ));
    }
    checks.push(match (platform, registration) {
        (Err(why), _) | (_, Some(Err(why))) => Check::skip("registration", why),
        (Ok(platform), Some(Ok(found))) => registration_check(platform, &inputs.name, found),
        (Ok(_), None) => Check::skip("registration", "not queried"),
    });
    let mut client = daemon(&inputs.endpoint, &mut checks).await;
    if let Some(config) = &config {
        checks.extend(probes(inputs, config, &mut client).await);
        checks.extend(formats(inputs, config, &mut client).await);
    }
    if let Some(config) = &config {
        checks.extend(if client.is_some() {
            served_config(config, &served(inputs, config, &mut client).await)
        } else {
            vec![Check::skip("served_config", "the daemon did not answer")]
        });
    }
    if let Some(config) = &config {
        checks.extend(channels(inputs, config, &mut client).await);
    }
    checks.push(log(inputs));
    checks
}

/// `notify` of each configured identity (of `--identity` only, when given), from
/// `notify.channel.list` on the client that answered `hello`; skipped when none did.
async fn channels(inputs: &Inputs, config: &Config, client: &mut Option<Client>) -> Vec<Check> {
    let mut checks = Vec::new();
    for name in config.identities.keys() {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let params = IdentityParams {
            identity: name.clone(),
        };
        let answer =
            ask::<method::NotifyChannelList>(client, bosun_client::CONNECT_TIMEOUT, &params).await;
        checks.extend(notify(name, answer));
    }
    checks
}

/// `notify` (#9) of `identity` from the daemon's answer to `notify.channel.list` (`None`: the
/// daemon did not answer): one check per channel, naming it, its kind and whether its secret
/// is in the credential store, never the secret's value.
pub(crate) fn notify(identity: &str, answer: Option<Result<Channels, Error>>) -> Vec<Check> {
    let checks = match answer {
        None => vec![Check::skip("notify", "the daemon did not answer")],
        Some(Ok(list)) if list.channels.is_empty() => vec![Check::ok("notify", "no channels")],
        Some(Ok(list)) => list
            .channels
            .iter()
            .map(|c| {
                // Mutant (`mutant_doctor_notify_secret_unchecked`): a missing secret is ok.
                if c.secret_present
                    || bosun_mutant::mutant!("mutant_doctor_notify_secret_unchecked")
                {
                    Check::ok(
                        "notify",
                        format!("channel {} ({}): secret present", c.name, c.kind),
                    )
                } else {
                    Check::fail(
                        "notify",
                        format!(
                            "channel {} ({}): its secret is missing from the credential store \
                             (entry {})",
                            c.name, c.kind, c.secret_entry
                        ),
                        format!(
                            "remove it and add it again: `bosun notify remove {0} --identity \
                             {identity}`, then `bosun notify add {0} --kind {1} ... --identity \
                             {identity}` with the secret on standard input",
                            c.name, c.kind
                        ),
                    )
                }
            })
            .collect(),
        Some(Err(Error::Rpc(e))) if e.code == code::METHOD_NOT_FOUND => vec![Check::warn(
            "notify",
            format!(
                "this bosund does not know notify.channel.list: {}",
                e.message
            ),
            "install bosun and bosund of one release",
        )],
        Some(Err(e)) => vec![Check::fail(
            "notify",
            format!("notify.channel.list: {e}"),
            "run bosund in a terminal to see why it does not answer",
        )],
    };
    checks.into_iter().map(|c| c.of(identity)).collect()
}

/// The daemon's log file (#137): where to look when the daemon stops or refuses an attempt,
/// since the logon task discards its standard error.
fn log(inputs: &Inputs) -> Check {
    let (Some(config), Ok(endpoint)) = (
        inputs.config.clone().or_else(bosun_config::default_path),
        &inputs.endpoint,
    ) else {
        return Check::skip("log", "no configuration file or endpoint to place it by");
    };
    let file = bosun_client::log::path(&config, endpoint);
    match std::fs::metadata(&file) {
        Ok(meta) => Check::ok("log", format!("{} ({} bytes)", file.display(), meta.len())),
        Err(_) => Check::skip(
            "log",
            format!(
                "{}: not written yet; the daemon writes it from its start",
                file.display()
            ),
        ),
    }
}

fn config(inputs: &Inputs, checks: &mut Vec<Check>) -> Option<Config> {
    let Some(path) = inputs.config.clone().or_else(bosun_config::default_path) else {
        checks.push(Check::fail(
            "config",
            "no configuration file: neither --config nor BOSUN_CONFIG is set, and the \
             environment names no home directory",
            "pass --config <file> or set BOSUN_CONFIG",
        ));
        return None;
    };
    match bosun_config::load(&path, &NoProbe) {
        Ok(config) => {
            let mut detail = format!(
                "{}: {} identities, {} repositories",
                path.display(),
                config.identities.len(),
                config.repos.len()
            );
            if !config.notices.is_empty() {
                let _ = write!(
                    detail,
                    "; {} keys not read by this version",
                    config.notices.len()
                );
            }
            checks.push(Check::ok("config", detail));
            Some(config)
        }
        Err(e @ bosun_config::Error::Read { .. }) => {
            checks.push(Check::fail(
                "config",
                e.to_string(),
                format!(
                    "create {} (its format is in the bosun-config documentation), or pass \
                     --config <file>",
                    path.display()
                ),
            ));
            None
        }
        Err(e) => {
            checks.push(Check::fail(
                "config",
                format!("{}: {e}", path.display()),
                "correct each problem listed, at its line and column",
            ));
            None
        }
    }
}

fn identities(inputs: &Inputs, config: &Config, checks: &mut Vec<Check>) {
    if let Some(name) = &inputs.identity
        && !config.identities.contains_key(name)
    {
        checks.push(Check::fail(
            "identity",
            format!("the configuration has no identity `{name}`"),
            format!("add [identity.{name}] to the configuration, or pass another --identity"),
        ));
        return;
    }
    let probe = SystemProbe::new();
    let window = config.retention.reingest_window;
    for (name, identity) in &config.identities {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let dir = &identity.claude_config_dir;
        if dir.is_dir() {
            checks.push(Check::ok("claude_config_dir", dir.display().to_string()).of(name));
            // Mutant `mutant_doctor_skip_retention` (#28): the retention check is not run.
            if !bosun_mutant::mutant!("mutant_doctor_skip_retention") {
                checks.push(retention(dir, window).of(name));
            }
            checks.push(notify_hook(name, dir).of(name));
        } else {
            checks.push(
                Check::fail(
                    "claude_config_dir",
                    format!("{} is not a directory", dir.display()),
                    format!(
                        "run Claude Code once with CLAUDE_CONFIG_DIR={}, or correct \
                         identity.{name}.claude_config_dir",
                        dir.display()
                    ),
                )
                .of(name),
            );
            checks.push(Check::skip("retention", "no configuration directory").of(name));
        }
        checks.push(database_disk(&probe, name, &identity.database).of(name));
    }
}

/// Days, rounded up.
fn days(window: Duration) -> u64 {
    window.as_secs().div_ceil(86_400)
}

/// Claude Code's transcript retention in `dir` against the reingest window (#3, "Replay").
pub(crate) fn retention(dir: &Path, window: Duration) -> Check {
    let file = dir.join("settings.json");
    let fix = {
        format!(
            "set \"cleanupPeriodDays\": {} (or more) in {}, or lower \
             retention.reingest_window",
            days(window),
            file.display()
        )
    };
    let period = match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Check::warn(
                "retention",
                format!("cannot read {}: {e}", file.display()),
                "make the file readable",
            );
        }
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Err(e) => {
                return Check::warn(
                    "retention",
                    format!("{} is not valid JSON: {e}", file.display()),
                    "correct the file; Claude Code reads it too",
                );
            }
            Ok(value) => match value.get("cleanupPeriodDays") {
                None => None,
                Some(days) => match days.as_u64() {
                    Some(days) => Some(days),
                    None => {
                        return Check::warn(
                            "retention",
                            format!(
                                "cleanupPeriodDays in {} is {days}, not a whole number of days",
                                file.display()
                            ),
                            fix.clone(),
                        );
                    }
                },
            },
        },
    };
    let (period, source) = match period {
        Some(days) => (
            days,
            format!("cleanupPeriodDays {days} in {}", file.display()),
        ),
        None => (
            DEFAULT_CLEANUP_PERIOD_DAYS,
            format!(
                "cleanupPeriodDays not set in {}: Claude Code's default, {DEFAULT_CLEANUP_PERIOD_DAYS}",
                file.display()
            ),
        ),
    };
    let window_text = format!("the reingest window of {} days", days(window));
    if u128::from(period) * 86_400 < u128::from(window.as_secs()) {
        Check::warn(
            "retention",
            format!(
                "{source}: Claude Code deletes transcripts sooner than {window_text}, so a \
                 reingest cannot reach that far back"
            ),
            fix.clone(),
        )
    } else {
        Check::ok("retention", format!("{source}, at least {window_text}"))
    }
}

/// `notify_hook`: bosun's hook in the identity `name`'s Claude user settings in `dir`.
pub(crate) fn notify_hook(name: &str, dir: &Path) -> Check {
    let file = dir.join(hook::SETTINGS);
    let install = format!("bosun hook install --identity {name}");
    let settings = match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(e) => {
            return Check::warn(
                "notify_hook",
                format!("cannot read {}: {e}", file.display()),
                "make the file readable",
            );
        }
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(e) => {
                return Check::warn(
                    "notify_hook",
                    format!("{} is not valid JSON: {e}", file.display()),
                    "correct the file; Claude Code reads it too",
                );
            }
        },
    };
    let events = hook::installed_events(&settings);
    if events.is_empty() {
        return Check::ok(
            "notify_hook",
            format!("not installed in {}", file.display()),
        )
        .fix(install);
    }
    let commands = hook::installed_commands(&settings);
    for command in &commands {
        let named = hook::command_identity(command);
        // Mutant `mutant_doctor_hook_other_identity_ok` (#208): a hook of another identity
        // passes.
        if !bosun_mutant::mutant!("mutant_doctor_hook_other_identity_ok") && named != Some(name) {
            return Check::warn(
                "notify_hook",
                format!(
                    "the hook in {} names the identity {}, not {name}: the daemon refuses \
                     every call, the transcripts lying under {name}'s directory",
                    file.display(),
                    named.unwrap_or("(none)")
                ),
                format!("bosun hook uninstall --identity {name}, then {install}"),
            );
        }
    }
    for command in &commands {
        match hook::command_path(command) {
            Some(path) if Path::new(path).is_file() => {}
            path => {
                return Check::warn(
                    "notify_hook",
                    format!(
                        "the hook in {} runs {}, which does not exist",
                        file.display(),
                        path.unwrap_or(command)
                    ),
                    format!("install again: {install}"),
                );
            }
        }
    }
    let missing: Vec<&str> = hook::EVENTS
        .into_iter()
        .filter(|e| !events.iter().any(|have| have == e))
        .collect();
    if !missing.is_empty() {
        return Check::warn(
            "notify_hook",
            format!(
                "the hook in {} lacks {}",
                file.display(),
                missing.join(", ")
            ),
            format!("install again: {install}"),
        );
    }
    Check::ok(
        "notify_hook",
        format!("installed ({})", hook::EVENTS.join(", ")),
    )
}

fn database_disk(probe: &SystemProbe, name: &str, database: &Path) -> Check {
    let Some(dir) = database.parent() else {
        return Check::skip("database_disk", "the database names a root");
    };
    match probe.probe(dir) {
        Disk::Local => Check::ok(
            "database_disk",
            format!("{} is on a local disk", dir.display()),
        ),
        Disk::Network(why) | Disk::Synced(why) => Check::fail(
            "database_disk",
            why,
            format!(
                "move identity.{name}.database to a directory on a local disk that no sync \
                 client copies"
            ),
        ),
    }
}

/// The agent settings files that can declare hooks, in a repository's `.claude` (#75).
const AGENT_SETTINGS: [&str; 2] = ["settings.json", "settings.local.json"];

/// `stop_hook` of each configured repository.
fn repositories(inputs: &Inputs, config: &Config, checks: &mut Vec<Check>) {
    for (name, repo) in &config.repos {
        if inputs
            .identity
            .as_ref()
            .is_some_and(|only| *only != repo.identity)
        {
            continue;
        }
        checks.push(stop_hook(name, &repo.path).of(&repo.identity));
        if let Some(identity) = config.identities.get(&repo.identity) {
            checks.push(
                auto_memory(name, &identity.claude_config_dir, &repo.path).of(&repo.identity),
            );
        }
    }
}

/// Claude Code's project directory name for `root`: every character other than an ASCII
/// letter or digit becomes `-` (`C:\src\app` is `C--src-app`).
fn project_dir_name(root: &Path) -> String {
    root.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The auto memory directory of repository `name` at `root` under `config_dir` (#135): named
/// when it exists, since sessions bosun ran before #135 may have written into it.
pub(crate) fn auto_memory(name: &str, config_dir: &Path, root: &Path) -> Check {
    let dir = config_dir
        .join("projects")
        .join(project_dir_name(root))
        .join("memory");
    if dir.is_dir() {
        Check::ok(
            "auto_memory",
            format!("repo.{name}: auto memory at {}", dir.display()),
        )
        .fix(
            "bosun sessions no longer read or write it (#135); review it for notes that \
             sessions bosun ran before wrote, and remove what you did not mean to keep",
        )
    } else {
        Check::ok(
            "auto_memory",
            format!("repo.{name}: no auto memory at {}", dir.display()),
        )
    }
}

/// Whether a `hooks.Stop` value declares anything: `null` and empty are not hooks.
fn declares(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Array(entries) => !entries.is_empty(),
        serde_json::Value::Object(entries) => !entries.is_empty(),
        _ => true,
    }
}

/// A stop hook left in repository `name` at `root` by an in-repository loop (#75): Claude
/// Code's `.claude/settings.json` and `.claude/settings.local.json`, each looked at for a
/// `hooks.Stop` entry. Every file that has one is named.
pub(crate) fn stop_hook(name: &str, root: &Path) -> Check {
    if !root.is_dir() {
        return Check::skip(
            "stop_hook",
            format!("repo.{name}: {} is not a directory", root.display()),
        );
    }
    let dir = root.join(".claude");
    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    for file in AGENT_SETTINGS.map(|f| dir.join(f)) {
        let text = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                unreadable.push(format!("cannot read {}: {e}", file.display()));
                continue;
            }
            Ok(text) => text,
        };
        match serde_json::from_str::<serde_json::Value>(&text) {
            Err(e) => unreadable.push(format!("{} is not valid JSON: {e}", file.display())),
            Ok(value) => {
                if value.pointer("/hooks/Stop").is_some_and(declares) {
                    found.push(file.display().to_string());
                }
            }
        }
    }
    if !found.is_empty() {
        let files = found.join(", ");
        return Check::warn(
            "stop_hook",
            format!(
                "repo.{name}: a Stop hook in {files}; a hook that refuses the end of a turn \
                 keeps the headless sessions bosun runs there from exiting"
            ),
            format!(
                "remove the Stop entry from \"hooks\" in {files}, and the script it runs \
                 (docs/migration.md)"
            ),
        );
    }
    if !unreadable.is_empty() {
        return Check::warn(
            "stop_hook",
            format!("repo.{name}: {}", unreadable.join("; ")),
            "correct the file; Claude Code reads it too",
        );
    }
    Check::ok(
        "stop_hook",
        format!(
            "repo.{name}: no Stop hook in {}",
            AGENT_SETTINGS
                .map(|f| dir.join(f).display().to_string())
                .join(" or ")
        ),
    )
}

/// The `PATH` the daemon gets: the registration's, else this process's (see the module
/// documentation), and how to name it.
struct DaemonPath {
    path: Option<OsString>,
    source: &'static str,
}

impl DaemonPath {
    fn new(registered: Option<String>) -> Self {
        match registered {
            Some(path) => Self {
                path: Some(path.into()),
                source: "the PATH the registration gives the daemon",
            },
            None => Self {
                path: std::env::var_os("PATH"),
                source: if cfg!(windows) {
                    "this PATH, which the logon task inherits from your environment"
                } else {
                    "this PATH, which bosun install gives the daemon"
                },
            },
        }
    }

    fn find(&self, program: &str) -> Option<PathBuf> {
        tools::find_program(program, self.path.as_deref())
    }

    fn shell(&self, configured: Option<&str>) -> Option<PathBuf> {
        tools::verdict_shell(configured, self.path.as_deref())
    }
}

/// `name` with the platform's executable suffix.
fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The fix of a tool missing from the daemon's `PATH`.
fn on_path_fix(what: &str) -> String {
    format!(
        "install {what} and put its directory on PATH, then run bosun install again so the \
         registration takes the new PATH"
    )
}

/// `git` on the daemon's `PATH`.
fn git(path: &DaemonPath) -> Check {
    match path.find("git") {
        Some(git) => Check::ok("git", format!("{} on {}", git.display(), path.source)),
        None => Check::fail(
            "git",
            format!("no {} on {}", exe("git"), path.source),
            on_path_fix("git"),
        ),
    }
}

/// A tool that is missing: a failure when it is `required`, else a warning.
fn missing(name: &'static str, required: bool, detail: String, fix: String) -> Check {
    if required {
        Check::fail(name, detail, fix)
    } else {
        Check::warn(name, format!("{detail}; not needed until it has work"), fix)
    }
}

/// The verdict shell, the agent CLI and `gh` on the daemon's `PATH` (#71). Each is required
/// when the configuration gives the daemon work (a repository with a queue) or could not be
/// read; `gh` also when an identity names a `github_login`. Returns where `gh` is.
fn tool_paths(
    config: Option<&Config>,
    path: &DaemonPath,
    checks: &mut Vec<Check>,
) -> Option<PathBuf> {
    let queued: Vec<(&String, &bosun_config::Repo)> = config.map_or_else(Vec::new, |c| {
        c.repos.iter().filter(|(_, r)| r.queue.is_some()).collect()
    });
    let works = config.is_none() || !queued.is_empty();

    // The default shell, unless every repository with a queue names its own.
    if queued.is_empty() || queued.iter().any(|(_, r)| r.verdict.shell.is_none()) {
        let what = if cfg!(windows) {
            "sh.exe of the Git installation"
        } else {
            "sh"
        };
        checks.push(match path.shell(None) {
            Some(sh) => Check::ok("sh", format!("{} on {}", sh.display(), path.source)),
            None => missing(
                "sh",
                works,
                format!("no {what} for verdicts on {}", path.source),
                if cfg!(windows) {
                    "install Git for Windows, which provides sh.exe, or set \
                     repo.<name>.verdict.shell"
                        .to_owned()
                } else {
                    on_path_fix("sh")
                },
            ),
        });
    }
    for (name, repo) in &queued {
        let Some(shell) = repo.verdict.shell.as_deref() else {
            continue;
        };
        checks.push(match path.shell(Some(shell)) {
            Some(sh) => Check::ok(
                "sh",
                format!(
                    "repo.{name}.verdict.shell: {} on {}",
                    sh.display(),
                    path.source
                ),
            ),
            None => Check::fail(
                "sh",
                format!(
                    "repo.{name}.verdict.shell `{shell}` is not found on {}",
                    path.source
                ),
                format!("install {shell}, or correct repo.{name}.verdict.shell"),
            ),
        });
    }

    checks.push(match path.find("claude") {
        Some(claude) => Check::ok("claude", format!("{} on {}", claude.display(), path.source)),
        None => missing(
            "claude",
            works,
            format!(
                "no {} (the agent CLI, Claude Code) on {}",
                exe("claude"),
                path.source
            ),
            on_path_fix("Claude Code"),
        ),
    });

    let logins = config.is_some_and(|c| c.identities.values().any(|i| i.github_login.is_some()));
    let gh = path.find("gh");
    checks.push(match &gh {
        Some(gh) => Check::ok("gh", format!("{} on {}", gh.display(), path.source)),
        None => missing(
            "gh",
            works || logins,
            format!("no {} (the GitHub CLI) on {}", exe("gh"), path.source),
            on_path_fix("the GitHub CLI (gh)"),
        ),
    });
    gh
}

/// How long `gh` has to name the login.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// The viewer's login, as the GitHub transport asks for it (D5 of #7).
const VIEWER_QUERY: &str = "query{viewer{login}}";

/// Variables through which `gh` would use another token or configuration than the identity's.
const GH_OVERRIDES: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_HOST",
];

/// The `gh` command that names the login of `gh_config_dir` on `host`.
fn login_command(gh: &Path, host: &str, gh_config_dir: &Path, path: &DaemonPath) -> Command {
    #[allow(
        clippy::disallowed_methods,
        reason = "the CLI's children share the user's console on purpose"
    )]
    let mut command = Command::new(gh);
    command
        .args(["api", "graphql", "--hostname", host, "-f"])
        .arg(format!("query={VIEWER_QUERY}"))
        .args(["--jq", ".data.viewer.login"]);
    for var in GH_OVERRIDES {
        command.env_remove(var);
    }
    command
        .env("GH_CONFIG_DIR", gh_config_dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dirs) = &path.path {
        command.env("PATH", dirs);
    }
    command
}

/// Runs `command` for at most `timeout`: its trimmed stdout, or why not.
fn login_of(mut command: Command, timeout: Duration) -> Result<String, String> {
    let mut child = command.spawn().map_err(|e| format!("cannot run gh: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("gh did not answer within {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("cannot wait for gh: {e}")),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("cannot read the output of gh: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        Err(format!(
            "gh exited with {}: {}",
            output.status,
            first.trim()
        ))
    }
}

/// The `github_login` check of identity `name`, from what `gh` answered.
fn login_check(
    name: &str,
    expected: &str,
    host: &str,
    gh_config_dir: &Path,
    answer: Result<String, String>,
) -> Check {
    let dir = gh_config_dir.display();
    let relogin =
        format!("log in as {expected}: GH_CONFIG_DIR={dir} gh auth login --hostname {host}");
    match answer {
        // GitHub logins are case-insensitive.
        Ok(login) if login.eq_ignore_ascii_case(expected) => Check::ok(
            "github_login",
            format!("{dir} answers as {login} on {host}"),
        ),
        Ok(login) if login.is_empty() => Check::fail(
            "github_login",
            format!("{dir} named no login on {host}"),
            relogin,
        ),
        Ok(login) => Check::fail(
            "github_login",
            format!(
                "{dir} answers as {login} on {host}, not as {expected} \
                 (identity.{name}.github_login)"
            ),
            format!("{relogin}, or correct identity.{name}.github_login"),
        ),
        Err(why) => Check::fail("github_login", format!("{dir} on {host}: {why}"), relogin),
    }
}

/// `github_login` of each identity that names one (#71).
fn logins(inputs: &Inputs, config: &Config, gh: &Path, path: &DaemonPath, checks: &mut Vec<Check>) {
    for (name, identity) in &config.identities {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let Some(expected) = &identity.github_login else {
            continue;
        };
        let host = &identity.github_host;
        let check = match &identity.gh_config_dir {
            None => Check::fail(
                "github_login",
                format!("identity.{name}.github_login is set, but gh_config_dir is not"),
                format!(
                    "set identity.{name}.gh_config_dir to the GH_CONFIG_DIR where {expected} \
                     is logged in"
                ),
            ),
            Some(dir) => {
                let answer = login_of(login_command(gh, host, dir, path), LOGIN_TIMEOUT);
                login_check(name, expected, host, dir, answer)
            }
        };
        checks.push(check.of(name));
    }
}

/// The Codex CLI version bosun's Codex sessions were measured with (#299): another version is
/// a warning, since its sandbox, flags or output may have moved.
const CODEX_TESTED_VERSION: &str = "0.172.0";

/// How long `codex --version` has to answer.
const CODEX_VERSION_TIMEOUT: Duration = Duration::from_secs(30);

/// How long each sandboxed command may take. On Windows, a startup timeout warns about
/// one-time setup (#299): a session's MCP server has one minute (`HANDSHAKE`) to say hello.
const SANDBOX_PROBE_LIMIT: Duration = Duration::from_secs(30);

/// How a bounded program run ended.
#[derive(Debug)]
enum Ran {
    /// It exited: whether it succeeded, its trimmed stdout and the first line of its stderr.
    Exited {
        success: bool,
        status: String,
        stdout: String,
        stderr: String,
    },
    /// It ran past its limit; its process tree was killed.
    TimedOut,
    /// It could not be started or waited for.
    Failed(String),
}

/// A pipe read to its end on a thread of its own ([`drain`]): what it read so far, and the
/// thread.
struct Drained {
    read: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    thread: std::thread::JoinHandle<()>,
}

impl Drained {
    /// What was read so far.
    fn bytes(&self) -> Vec<u8> {
        self.read
            .lock()
            .map_or_else(|_| Vec::new(), |read| read.clone())
    }
}

/// Reads `pipe` to its end on a thread of its own, so a child that writes more than a pipe
/// holds never blocks on it while it is waited for. What is read is kept as it comes, so a
/// pipe that never ends (a grandchild holds it open, #311) still yields what came before.
fn drain(pipe: Option<impl std::io::Read + Send + 'static>) -> Drained {
    let read = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let into = read.clone();
    let thread = std::thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(n) => match into.lock() {
                    Ok(mut into) => into.extend_from_slice(&buffer[..n]),
                    Err(_) => return,
                },
            }
        }
    });
    Drained { read, thread }
}

/// How long the pipes may stay open after the child exited, at least, when its bound is near.
const PIPES_GRACE: Duration = Duration::from_millis(500);

/// Waits for both readers to end, until `deadline` when given. Whether they ended; when not,
/// the threads are left reading (a process the child left holds the pipes) and what they read
/// so far is what the run returns.
fn join_drained(readers: [&Drained; 2], deadline: Option<Instant>) -> bool {
    loop {
        if readers.iter().all(|r| r.thread.is_finished()) {
            return true;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `command` (stdin closed, output piped) and waits for it, at most `limit` when given:
/// past it, the process tree it spawned is killed. Both pipes are drained while it runs
/// ([`drain`]), so a chatty child ends when it is done, not at the limit; after its exit they
/// are read within the same limit, so a process it left holding them does not hold the run.
/// Returns how it ended and how long it took.
fn run_bounded(mut command: Command, limit: Option<Duration>) -> (Ran, Duration) {
    let started = Instant::now();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                Ran::Failed(format!("cannot start it: {e}")),
                started.elapsed(),
            );
        }
    };
    let (stdout, stderr) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if limit.is_some_and(|limit| started.elapsed() >= limit) => {
                // Only the tree this run spawned: by its pid, never by name.
                if crate::with::kill_tree(child.id()).is_err() {
                    let _ = child.kill();
                }
                let _ = child.wait();
                // A grandchild that kept a pipe open is gone with the tree; the readers end.
                return (Ran::TimedOut, started.elapsed());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return (Ran::Failed(format!("cannot wait: {e}")), started.elapsed()),
        }
    };
    // The readers end when every holder of the pipes closed them: a grandchild that inherited
    // them may never (#311), so they are waited for within the same bound, and at least a
    // moment after the exit.
    // Mutant (`mutant_doctor_unbounded_join`): the readers are waited for, however long.
    let deadline = limit
        .filter(|_| !bosun_mutant::mutant!("mutant_doctor_unbounded_join"))
        .map(|limit| (started + limit).max(Instant::now() + PIPES_GRACE));
    join_drained([&stdout, &stderr], deadline);
    let (stdout, stderr) = (stdout.bytes(), stderr.bytes());
    let ran = Ran::Exited {
        success: status.success(),
        status: status.to_string(),
        stdout: String::from_utf8_lossy(&stdout).trim().to_owned(),
        stderr: String::from_utf8_lossy(&stderr)
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_owned(),
    };
    (ran, started.elapsed())
}

/// A command of `program` that sees the daemon's `PATH`.
fn program_command(program: &Path, path: &DaemonPath) -> Command {
    #[allow(
        clippy::disallowed_methods,
        reason = "the CLI's children share the user's console on purpose"
    )]
    let mut command = Command::new(program);
    if let Some(dirs) = &path.path {
        command.env("PATH", dirs);
    }
    command
}

/// Whether `identity` runs Codex: it names a `codex_home` or has a preset of provider `codex`.
fn runs_codex(identity: &bosun_config::Identity) -> bool {
    identity.codex_home.is_some() || identity.presets.values().any(|p| p.provider == "codex")
}

/// The Codex checks (#299, #302) of each identity that runs Codex (of `only`, when given):
/// `codex` on the daemon's `PATH`, its `codex_version`, and per identity `codex_home`,
/// `codex_sandbox`, `codex_reads` and the sandbox tool checks. Nothing when no identity runs Codex.
fn codex(
    config: &Config,
    only: Option<&str>,
    path: &DaemonPath,
    profile: Option<&Path>,
    limit: Duration,
) -> Vec<Check> {
    let identities: Vec<_> = config
        .identities
        .iter()
        .filter(|(name, identity)| only.is_none_or(|o| o == name.as_str()) && runs_codex(identity))
        .collect();
    if identities.is_empty() {
        return Vec::new();
    }
    let mut checks = Vec::new();
    let program = path.find("codex");
    match &program {
        Some(codex) => {
            checks.push(Check::ok(
                "codex",
                format!("{} on {}", codex.display(), path.source),
            ));
            let mut command = program_command(codex, path);
            command.arg("--version");
            checks.push(codex_version(
                codex,
                run_bounded(command, Some(CODEX_VERSION_TIMEOUT)).0,
            ));
        }
        None => checks.push(Check::fail(
            "codex",
            format!("no {} (the Codex CLI) on {}", exe("codex"), path.source),
            on_path_fix("the Codex CLI (codex)"),
        )),
    }
    for (name, identity) in identities {
        checks.push(codex_home(name, identity.codex_home.as_deref()).of(name));
        let mut sandbox = match (&program, &identity.codex_home) {
            (None, _) => vec![Check::skip(
                "codex_sandbox",
                "no codex on the daemon's PATH",
            )],
            (Some(codex), Some(dir)) if dir.is_dir() => sandbox_probe(
                codex,
                dir,
                &work_dir(name, identity),
                path,
                limit,
                &identity.codex_probe,
            ),
            _ => vec![Check::skip("codex_sandbox", "no codex_home directory")],
        };
        // The startup check is first, followed by any sandbox tool checks.
        sandbox.insert(1, codex_reads(name, config, profile, cfg!(windows)));
        checks.extend(sandbox.into_iter().map(|check| check.of(name)));
    }
    checks
}

/// Reports configured paths the Windows sandbox user can read (#299, #302). Repositories and
/// worktrees are deliberately omitted: reading other checkouts is accepted, with the risk of
/// working from stale state. The comparison is lexical, like the configuration's path checks:
/// it uses absolute, case-insensitive paths and compares whole components without resolving links.
fn codex_reads(name: &str, config: &Config, profile: Option<&Path>, windows: bool) -> Check {
    const NAME: &str = "codex_reads";
    const MAX_PATHS: usize = 10;
    let fix =
        format!("give {name} no Codex preset on this machine; bosun does not enforce this (#302)");
    let Some((profile, profile_key)) = profile
        .filter(|path| windows && path.is_absolute())
        .and_then(|path| codex_read_path_key(path).map(|key| (path, key)))
    else {
        return Check::warn(
            NAME,
            format!(
                "not measured on this platform; assume a Codex session of {name} reads every file you can"
            ),
            fix,
        );
    };

    let identity_paths = config.identities.iter().flat_map(|(owner, identity)| {
        let other = owner != name;
        [
            ("database", other.then_some(identity.database.as_path())),
            (
                "claude_config_dir",
                other.then_some(identity.claude_config_dir.as_path()),
            ),
            ("codex_home", identity.codex_home.as_deref()),
            ("gh_config_dir", identity.gh_config_dir.as_deref()),
            (
                "git_config",
                identity.git_config.as_deref().filter(|_| other),
            ),
            ("ssh_key", identity.ssh_key.as_deref()),
        ]
        .into_iter()
        .filter_map(move |(field, path)| Some(("identity", owner, field, path?)))
    });
    // Mutant (`mutant_doctor_codex_reads_own_repos`): list exposed repositories too.
    let repo_paths = config
        .repos
        .iter()
        .filter(|_| bosun_mutant::mutant!("mutant_doctor_codex_reads_own_repos"))
        .map(|(repo, config)| ("repo", repo, "path", config.path.as_path()));
    let mut exposed = identity_paths.chain(repo_paths).filter(|(_, _, _, path)| {
        // Mutant (`mutant_doctor_codex_reads_nothing`): report no exposed path.
        if bosun_mutant::mutant!("mutant_doctor_codex_reads_nothing") {
            return false;
        }
        let Some(key) = codex_read_path_key(path) else {
            return true;
        };
        // Mutant (`mutant_doctor_codex_reads_by_prefix`): a string prefix is enough.
        if bosun_mutant::mutant!("mutant_doctor_codex_reads_by_prefix") {
            !key.starts_with(&profile_key)
        } else {
            !Path::new(&key).starts_with(&profile_key)
        }
    });

    let mut paths: Vec<_> = exposed
        .by_ref()
        .take(MAX_PATHS)
        .map(|(table, owner, field, path)| format!("{table}.{owner}.{field} {}", path.display()))
        .collect();
    if paths.is_empty() {
        return Check::ok(
            NAME,
            format!(
                "nothing of another identity lies outside {}",
                profile.display()
            ),
        );
    }
    let more = exposed.count();
    if more > 0 {
        paths.push(format!("and {more} more"));
    }
    Check::warn(
        NAME,
        format!("a Codex session of {name} can read: {}", paths.join("; ")),
        format!(
            "move them under {} (closed to Codex's sandbox user), or {fix}",
            profile.display()
        ),
    )
}

fn codex_read_path_key(path: &Path) -> Option<String> {
    let absolute = std::path::absolute(path).ok()?;
    Some(absolute.to_str()?.to_lowercase())
}

/// `codex_version`, from what `codex --version` answered (`codex-cli 0.172.0`).
fn codex_version(codex: &Path, ran: Ran) -> Check {
    let fix = format!(
        "install Codex CLI {CODEX_TESTED_VERSION} (npm install -g @openai/codex@{CODEX_TESTED_VERSION}), \
         or watch the first Codex sessions under this version"
    );
    match ran {
        Ran::Exited {
            success: true,
            stdout,
            ..
        } => {
            let first = stdout.lines().next().unwrap_or("").trim();
            match first.split_whitespace().last() {
                Some(version) if version == CODEX_TESTED_VERSION => {
                    Check::ok("codex_version", first.to_owned())
                }
                Some(version) => Check::warn(
                    "codex_version",
                    format!(
                        "{first}: bosun is tested with Codex CLI {CODEX_TESTED_VERSION} (#299), \
                         not {version}"
                    ),
                    fix,
                ),
                None => Check::warn(
                    "codex_version",
                    format!("{} --version printed nothing", codex.display()),
                    fix,
                ),
            }
        }
        Ran::Exited { stderr, .. } => Check::warn(
            "codex_version",
            format!("{} --version failed: {stderr}", codex.display()),
            fix,
        ),
        Ran::TimedOut => Check::warn(
            "codex_version",
            format!(
                "{} --version did not answer within {} s",
                codex.display(),
                CODEX_VERSION_TIMEOUT.as_secs()
            ),
            fix,
        ),
        Ran::Failed(why) => Check::warn(
            "codex_version",
            format!("{} --version: {why}", codex.display()),
            fix,
        ),
    }
}

/// `codex_home` of identity `name`: the directory exists and holds the login (`auth.json`).
/// That no other identity names the same directory is the configuration's own check (#2).
fn codex_home(name: &str, home: Option<&Path>) -> Check {
    let Some(dir) = home else {
        return Check::fail(
            "codex_home",
            format!("identity.{name} has a Codex preset and no codex_home"),
            format!("set identity.{name}.codex_home to the CODEX_HOME of its Codex account"),
        );
    };
    let login = format!("log in: CODEX_HOME={} codex login", dir.display());
    if !dir.is_dir() {
        return Check::fail(
            "codex_home",
            format!("{} is not a directory", dir.display()),
            format!("{login}, or correct identity.{name}.codex_home"),
        );
    }
    let auth = dir.join("auth.json");
    // Mutant (`mutant_doctor_codex_login_ignored`): a Codex home without its login is ok.
    if auth.is_file() || bosun_mutant::mutant!("mutant_doctor_codex_login_ignored") {
        Check::ok("codex_home", format!("{} is logged in", dir.display()))
    } else {
        Check::fail(
            "codex_home",
            format!("{} has no auth.json: Codex is not logged in", dir.display()),
            login,
        )
    }
}

/// The directory of identity `name`'s session files, as the daemon makes it (`bosund`'s
/// `loops::Kit`): `bosun-work/<name>` next to the identity's database.
fn work_dir(name: &str, identity: &bosun_config::Identity) -> PathBuf {
    identity
        .database
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("bosun-work")
        .join(name)
}

/// Checks sandbox startup, then runs each tool in the same sandbox profile, directory and
/// `CODEX_HOME`, with its own time limit. The first command on Windows can trigger one-time
/// setup (measured at 11 minutes, #299). The writable root is under the identity's work dir.
fn sandbox_probe(
    codex: &Path,
    codex_home: &Path,
    work_dir: &Path,
    path: &DaemonPath,
    limit: Duration,
    extra: &BTreeSet<String>,
) -> Vec<Check> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = work_dir.join(format!(
        "bosun-doctor-sandbox-{}-{nanos}",
        std::process::id()
    ));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return vec![Check::skip(
            "codex_sandbox",
            format!("cannot create {}: {e}", dir.display()),
        )];
    }
    let args = ["sandbox", "-P", ":workspace", "-C"];
    let tail: &[&str] = if cfg!(windows) {
        &["cmd", "/d", "/c", "exit", "0"]
    } else {
        &["/bin/sh", "-c", "exit 0"]
    };
    let command = |tail: &[&str]| {
        let mut command = program_command(codex, path);
        command
            .args(args)
            .arg(&dir)
            .arg("--")
            .args(tail)
            .env("CODEX_HOME", codex_home);
        command
    };
    // Mutant (`mutant_doctor_codex_probe_unbounded`): the probe is waited for, however long.
    let bound = (!bosun_mutant::mutant!("mutant_doctor_codex_probe_unbounded")).then_some(limit);
    let (ran, took) = run_bounded(command(tail), bound);
    let by_hand = format!(
        "CODEX_HOME={} codex {} <a new directory> -- {}",
        codex_home.display(),
        args.join(" "),
        if cfg!(windows) {
            tail.join(" ")
        } else {
            "/bin/sh -c 'exit 0'".to_owned()
        }
    );
    let startup = sandbox_startup(ran, took, limit, &by_hand);
    let mut checks = vec![startup];
    // Mutant (`mutant_doctor_probe_tools_skipped`): the probe runs only the startup command.
    if checks[0].status == Status::Ok && !bosun_mutant::mutant!("mutant_doctor_probe_tools_skipped")
    {
        let defaults = ["git", "cargo"];
        let extra = extra
            .iter()
            .map(String::as_str)
            .filter(|name| !defaults.contains(name));
        for program in defaults.into_iter().chain(extra) {
            // cmd resolves batch-file shims as well as .exe files, with AutoRun disabled.
            let tail: &[&str] = if cfg!(windows) {
                &["cmd", "/d", "/c", program, "--version"]
            } else {
                &[program, "--version"]
            };
            checks.push(sandbox_tool(
                program,
                run_bounded(command(tail), Some(limit)).0,
                limit,
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    checks
}

fn sandbox_startup(ran: Ran, took: Duration, limit: Duration, by_hand: &str) -> Check {
    match ran {
        Ran::Exited { success: true, .. } => Check::ok(
            "codex_sandbox",
            format!("a sandboxed command started in {} ms", took.as_millis()),
        ),
        Ran::Exited { stderr, .. } => Check::warn(
            "codex_sandbox",
            format!("the sandbox probe failed: {stderr}"),
            format!("run it by hand to see why: {by_hand}"),
        ),
        Ran::TimedOut if cfg!(windows) => Check::warn(
            "codex_sandbox",
            format!(
                "the sandbox probe ran past {} s and was killed: the sandbox's one-time setup \
                 is not done, and a card's session would time out on it",
                limit.as_secs()
            ),
            format!(
                "run once by hand and let it finish (it may take many minutes), before any \
                 Codex card: {by_hand}"
            ),
        ),
        Ran::TimedOut => Check::warn(
            "codex_sandbox",
            format!(
                "the sandbox probe ran past {} s and was killed",
                limit.as_secs()
            ),
            format!("run it by hand to see why: {by_hand}"),
        ),
        Ran::Failed(why) => Check::warn(
            "codex_sandbox",
            format!("the sandbox probe: {why}"),
            format!("run it by hand to see why: {by_hand}"),
        ),
    }
}

fn sandbox_tool(program: &str, ran: Ran, limit: Duration) -> Check {
    const NAME: &str = "codex_sandbox_tool";
    let why = match ran {
        Ran::Exited { success: true, .. } => return Check::ok(NAME, format!("{program} runs")),
        Ran::Exited {
            status,
            stdout,
            stderr,
            ..
        } => {
            let output = if stderr.is_empty() {
                stdout.lines().next().unwrap_or("")
            } else {
                &stderr
            };
            if output.is_empty() {
                status
            } else {
                format!("{status}: {output}")
            }
        }
        Ran::TimedOut => format!("did not finish within {} s and was killed", limit.as_secs()),
        Ran::Failed(why) => why,
    };
    Check::warn(
        NAME,
        format!("{program} --version failed in the Codex sandbox: {why}"),
        "install it outside the user profile, or put it on a path the sandbox user can read",
    )
}

fn registration_check(
    platform: Platform,
    name: &str,
    found: Option<install::Registration>,
) -> Check {
    let reinstall = if name == install::DEFAULT_NAME {
        "run bosun install".to_owned()
    } else {
        format!("run bosun install --name {name}")
    };
    let Some(found) = found else {
        return Check::fail(
            "registration",
            format!("no logon registration named `{name}`"),
            reinstall,
        );
    };
    if let Some(daemon) = &found.daemon
        && !daemon.is_file()
    {
        return Check::fail(
            "registration",
            format!(
                "{} runs {}, which does not exist",
                found.place,
                daemon.display()
            ),
            format!("{reinstall} again, from the bosun next to the bosund to run"),
        );
    }
    let runs = found
        .daemon
        .as_ref()
        .map_or_default(|d| format!(", runs {}", d.display()));
    if !found.loaded {
        let state = match platform {
            Platform::Macos => "not loaded into this login session",
            _ => "not enabled",
        };
        return Check::warn(
            "registration",
            format!("{}{runs}: {state}", found.place),
            reinstall,
        );
    }
    Check::ok("registration", format!("{}{runs}", found.place))
}

/// Who may open the endpoint (#4, #71): on Unix the socket's mode, which must be 0600.
#[cfg(unix)]
fn endpoint_acl(endpoint: &Endpoint) -> Check {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(endpoint.path()) {
        Err(e) => Check::fail(
            "endpoint_acl",
            format!("cannot read the mode of {endpoint}: {e}"),
            "make the socket's directory readable",
        ),
        Ok(meta) if meta.permissions().mode() & 0o777 == 0o600 => {
            Check::ok("endpoint_acl", format!("{endpoint} has mode 0600"))
        }
        Ok(meta) => Check::fail(
            "endpoint_acl",
            format!(
                "{endpoint} has mode {:04o}, not 0600: other users may connect",
                meta.permissions().mode() & 0o777
            ),
            "stop whatever listens there and start bosund again; it creates the socket with \
             mode 0600",
        ),
    }
}

/// Who may open the endpoint (#4, #71): on Windows the daemon checks it (see the module
/// documentation).
#[cfg(windows)]
fn endpoint_acl(_: &Endpoint) -> Check {
    Check::skip(
        "endpoint_acl",
        "bosund creates the pipe with a DACL of one entry, for its user, and refuses to \
         listen when the DACL it reads back differs",
    )
}

/// Other platforms have neither a socket mode nor a DACL to read here.
#[cfg(not(any(unix, windows)))]
fn endpoint_acl(_: &Endpoint) -> Check {
    Check::skip("endpoint_acl", "not checked on this platform")
}

/// `endpoint`, `endpoint_acl` and `daemon`: the client that answered `hello`, if one did.
async fn daemon(endpoint: &Result<Endpoint, String>, checks: &mut Vec<Check>) -> Option<Client> {
    let start = "start it: log in again, or run bosun install, which starts it now; run \
                 bosund in a terminal to see why it stops";
    let endpoint = match endpoint {
        Ok(endpoint) => endpoint,
        Err(why) => {
            checks.push(Check::fail(
                "endpoint",
                why.clone(),
                "pass --endpoint or set BOSUN_ENDPOINT",
            ));
            checks.push(Check::skip("daemon", "the endpoint has no name"));
            return None;
        }
    };
    let opened = tokio::time::timeout(bosun_client::CONNECT_TIMEOUT, bosun_client::open(endpoint))
        .await
        .unwrap_or(Err(Error::Timeout));
    let stream = match opened {
        Ok(stream) => stream,
        Err(e) => {
            checks.push(Check::fail("endpoint", e.to_string(), start));
            checks.push(Check::skip("daemon", "the endpoint is not reachable"));
            return None;
        }
    };
    checks.push(Check::ok("endpoint", format!("{endpoint} is reachable")));
    checks.push(endpoint_acl(endpoint));
    let hello = tokio::time::timeout(bosun_client::CONNECT_TIMEOUT, Client::over(stream))
        .await
        .unwrap_or(Err(Error::Timeout));
    let mut answered = None;
    checks.push(match hello {
        Ok(client) => {
            let hello = client.daemon();
            let check = Check::ok(
                "daemon",
                format!(
                    "bosund {} (pid {}, API version {}) answers",
                    hello.daemon_version, hello.pid, hello.api_version
                ),
            );
            answered = Some(client);
            check
        }
        Err(e @ Error::UnsupportedVersion { .. }) => Check::fail(
            "daemon",
            e.to_string(),
            "install bosun and bosund of one release",
        ),
        Err(e) => Check::fail(
            "daemon",
            format!("{endpoint} does not answer hello: {e}"),
            "stop whatever listens there and start bosund again",
        ),
    });
    answered
}

/// How long `doctor.probe` may take: the daemon gives its `gh --version` 30 s.
const PROBE_TIMEOUT: Duration = Duration::from_secs(40);

/// Calls `M` on `client` within `limit`: `None` when there is no client to ask. A call that
/// times out leaves its reply unread on the connection, where the next call would read it as
/// its own (and fail on its id): so its connection is dropped, and nothing more is asked.
async fn ask<M: Method>(
    client: &mut Option<Client>,
    limit: Duration,
    params: &M::Params,
) -> Option<Result<M::Result, Error>> {
    let answered = tokio::time::timeout(limit, client.as_mut()?.call::<M>(params)).await;
    if answered.is_err() && !bosun_mutant::mutant!("mutant_doctor_timeout_keeps_client") {
        // Mutant (`mutant_doctor_timeout_keeps_client`): the connection is kept, so the next
        // call reads the late reply and fails.
        *client = None;
    }
    Some(answered.unwrap_or(Err(Error::Timeout)))
}

/// `daemon_gh` of each configured identity (of `--identity` only, when given): `doctor.probe`
/// on the client that answered `hello`, or skipped when none did (or an earlier call timed
/// out, which drops it).
async fn probes(inputs: &Inputs, config: &Config, client: &mut Option<Client>) -> Vec<Check> {
    let mut checks = Vec::new();
    for name in config.identities.keys() {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let params = IdentityParams {
            identity: name.clone(),
        };
        checks.push(
            match ask::<method::DoctorProbe>(client, PROBE_TIMEOUT, &params).await {
                Some(answer) => daemon_gh(name, answer),
                None => Check::skip("daemon_gh", "the daemon did not answer").of(name),
            },
        );
    }
    checks
}

/// `daemon_gh` (#131) of `identity` from the daemon's answer to `doctor.probe`: whether the
/// daemon itself could start a child, which a check run in this process cannot tell.
pub(crate) fn daemon_gh(identity: &str, answer: Result<ProbeResult, Error>) -> Check {
    // Mutant (`mutant_doctor_daemon_gh_ignored`): the check is ok whatever the daemon answered.
    if bosun_mutant::mutant!("mutant_doctor_daemon_gh_ignored") {
        return Check::ok("daemon_gh", "bosund was asked to start gh").of(identity);
    }
    let check = match answer {
        Ok(probe) if probe.ok => {
            Check::ok("daemon_gh", format!("bosund started gh: {}", probe.detail))
        }
        Ok(probe) => Check::fail(
            "daemon_gh",
            format!("bosund cannot start {}: {}", probe.program, probe.detail),
            "the daemon cannot start a child process (for one, a daemon whose console host was \
             ended): run `bosun install`, which stops it by its pid and starts it again",
        ),
        Err(Error::Rpc(e)) if e.code == code::METHOD_NOT_FOUND => Check::warn(
            "daemon_gh",
            format!("this bosund does not know doctor.probe: {}", e.message),
            "install bosun and bosund of one release",
        ),
        Err(e) => Check::fail(
            "daemon_gh",
            format!("doctor.probe: {e}"),
            "run bosund in a terminal to see why it does not answer",
        ),
    };
    check.of(identity)
}

/// The share of unbilled usage lines, or of lines of unknown record types, above which
/// `ingest_format` warns, in percent.
const DRIFT_PERCENT: u64 = 1;

/// `ingest_format` of each configured identity (of `--identity` only, when given), from
/// `ingest.status` on the client that answered `hello`; skipped when none did.
async fn formats(inputs: &Inputs, config: &Config, client: &mut Option<Client>) -> Vec<Check> {
    let mut checks = Vec::new();
    for name in config.identities.keys() {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let params = IdentityParams {
            identity: name.clone(),
        };
        checks.push(
            match ask::<method::IngestStatus>(client, PROBE_TIMEOUT, &params).await {
                Some(Ok(status)) => ingest_format(name, &status),
                Some(Err(e)) => Check::warn(
                    "ingest_format",
                    format!("ingest.status: {e}"),
                    "see `served_config`; run bosund in a terminal to see why it does not answer",
                )
                .of(name),
                None => Check::skip("ingest_format", "the daemon did not answer").of(name),
            },
        );
    }
    checks
}

/// Whether `n` is more than [`DRIFT_PERCENT`] percent of `d`, in integers.
fn above_share(n: u64, d: u64) -> bool {
    u128::from(n) * 100 > u128::from(d) * u128::from(DRIFT_PERCENT)
}

/// `ingest_format` (#6) of `identity` from its `ingest.status`: a warning when more than
/// [`DRIFT_PERCENT`] percent of its usage-bearing lines billed nothing, or of its lines are of
/// unknown record types, as when the provider's transcript format moved under the parser.
pub(crate) fn ingest_format(identity: &str, status: &IngestStatus) -> Check {
    let drift = &status.drift;
    if drift.counted_files == 0 {
        return Check::ok(
            "ingest_format",
            "nothing counted yet; `bosun reingest` counts every file",
        )
        .of(identity);
    }
    let counts = format!(
        "{} usage records unbilled, {} of unknown record types",
        crate::render::share(drift.unbilled, drift.usage, ""),
        crate::render::share(drift.unknown, drift.lines, " lines"),
    );
    // Mutant (`mutant_doctor_ingest_format_ignored`): the check is ok whatever the counts.
    let drifted = !bosun_mutant::mutant!("mutant_doctor_ingest_format_ignored")
        && (above_share(drift.unbilled, drift.usage) || above_share(drift.unknown, drift.lines));
    let check = if drifted {
        let files = drift.files.len() as u64 + drift.more_files;
        Check::warn(
            "ingest_format",
            format!("{counts}, in {files} drifted files"),
            "the transcript format may have changed: `bosun ingest status` names the files; \
             install the newest bosun, then run `bosun reingest`",
        )
    } else {
        Check::ok("ingest_format", counts)
    };
    check.of(identity)
}

/// What [`served_config`] takes for an identity the daemon answers it does not serve.
pub(crate) const NOT_SERVED: &str = "the daemon serves no such identity";

/// The end of every difference [`served_config`] names, as the daemon's reload line says it.
const NEXT_START: &str = "takes effect at the next daemon start";

/// The fix of every difference [`served_config`] names.
const RESTART: &str = "restart the daemon (log in again, or run bosun install)";

/// `status.overview` of each configured identity (of `--identity` only, when given), asked on
/// the client that answered `hello`: the repositories the daemon serves, [`NOT_SERVED`], or
/// another error's text.
async fn served(
    inputs: &Inputs,
    config: &Config,
    client: &mut Option<Client>,
) -> BTreeMap<String, Result<Vec<RepoOverview>, String>> {
    let mut served = BTreeMap::new();
    for name in config.identities.keys() {
        if inputs.identity.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let params = IdentityParams {
            identity: name.clone(),
        };
        let asked = ask::<method::StatusOverview>(client, bosun_client::CONNECT_TIMEOUT, &params)
            .await
            .unwrap_or_else(|| {
                Err(Error::Protocol(
                    "not asked: the daemon did not answer an earlier call in time".to_owned(),
                ))
            });
        let answer = match asked {
            Ok(overview) => Ok(overview.repos),
            Err(Error::Rpc(e)) if e.code == code::UNKNOWN_IDENTITY => Err(NOT_SERVED.to_owned()),
            Err(e) => Err(e.to_string()),
        };
        served.insert(name.clone(), answer);
    }
    served
}

/// The kind of a configured queue, as `status.overview` names it.
fn queue_kind(queue: Option<&Queue>) -> &'static str {
    match queue {
        Some(Queue::LocalFile { .. }) => "local_file",
        Some(Queue::Projects { .. }) => "projects_v2",
        Some(Queue::Board) => "board",
        Some(_) => "other",
        None => "none",
    }
}

/// Where a configured queue is, as `status.overview` names it (`queue_source`).
fn queue_source(queue: Option<&Queue>) -> Option<String> {
    match queue {
        Some(Queue::LocalFile { file }) => Some(file.display().to_string()),
        Some(Queue::Projects { owner, number }) => Some(format!("{owner}/{number}")),
        Some(Queue::Board | _) | None => None,
    }
}

/// `served_config` (#186): the configuration against what the daemon serves, per identity of
/// `served` (what [`served`] asked). Each difference that only a daemon start applies is a
/// warning naming the repository or identity; none is one `ok`.
pub(crate) fn served_config(
    config: &Config,
    served: &BTreeMap<String, Result<Vec<RepoOverview>, String>>,
) -> Vec<Check> {
    // Mutant (`mutant_doctor_ignores_served_config`): nothing is compared.
    if bosun_mutant::mutant!("mutant_doctor_ignores_served_config") {
        return vec![Check::ok(
            "served_config",
            "the daemon serves the configuration as written",
        )];
    }
    let warn =
        |identity: &str, detail: String| Check::warn("served_config", detail, RESTART).of(identity);
    let served_under = |repo: &str| {
        served.iter().find_map(|(identity, repos)| {
            let repos = repos.as_ref().ok()?;
            repos
                .iter()
                .any(|r| r.repo == repo)
                .then_some(identity.as_str())
        })
    };
    let mut checks = Vec::new();
    for (identity, answer) in served {
        let repos = match answer {
            Ok(repos) => repos,
            Err(e) if e == NOT_SERVED => {
                checks.push(warn(
                    identity,
                    format!(
                        "identity {identity} is added: its store, ingest and loops take effect \
                         at the next daemon start"
                    ),
                ));
                continue;
            }
            Err(e) => {
                checks.push(
                    Check::warn(
                        "served_config",
                        format!("identity {identity}: the daemon's overview cannot be read: {e}"),
                        "run bosun doctor again; the daemon's log says why",
                    )
                    .of(identity),
                );
                continue;
            }
        };
        for (name, repo) in config.repos.iter().filter(|(_, r)| r.identity == *identity) {
            let Some(found) = repos.iter().find(|r| r.repo == *name) else {
                let detail = if served_under(name).is_some() {
                    format!("repository {name}: its identity changed: {NEXT_START}")
                } else {
                    format!("repository {name} is added: its loop {NEXT_START}")
                };
                checks.push(warn(identity, detail));
                continue;
            };
            let queue = repo.queue.as_ref();
            for (field, changed) in [
                ("queue", found.queue != queue_kind(queue)),
                ("queue", found.queue_source != queue_source(queue)),
                ("path", found.path != repo.path.display().to_string()),
            ] {
                let detail = format!("repository {name}: its {field} changed: {NEXT_START}");
                if changed && !checks.iter().any(|c| c.detail == detail) {
                    checks.push(warn(identity, detail));
                }
            }
        }
        for found in repos {
            match config.repos.get(&found.repo) {
                None => checks.push(warn(
                    identity,
                    format!(
                        "repository {} is removed: its loop claims nothing new and its item in \
                         flight goes to Needs you; the rest {NEXT_START}",
                        found.repo
                    ),
                )),
                // Configured under another identity: named under that one above when it was
                // asked too, else (`--identity`) here.
                Some(repo) if repo.identity != *identity => {
                    let detail = format!(
                        "repository {}: its identity changed: {NEXT_START}",
                        found.repo
                    );
                    // Mutant (`mutant_doctor_misses_identity_move`): a served repository
                    // configured under another identity is not compared.
                    if !bosun_mutant::mutant!("mutant_doctor_misses_identity_move")
                        && !checks.iter().any(|c| c.detail == detail)
                    {
                        checks.push(warn(identity, detail));
                    }
                }
                Some(_) => {}
            }
        }
    }
    if checks.is_empty() {
        checks.push(Check::ok(
            "served_config",
            "the daemon serves the configuration as written",
        ));
    }
    checks
}

/// The worst status of `checks`: `fail`, else `warn`, else `ok`.
pub(crate) fn overall(checks: &[Check]) -> Status {
    if checks.iter().any(|c| c.status == Status::Fail) {
        Status::Fail
    } else if checks.iter().any(|c| c.status == Status::Warn) {
        Status::Warn
    } else {
        Status::Ok
    }
}

/// The checks as text: one line each, the fix indented under it, then a summary.
pub(crate) fn text(checks: &[Check]) -> String {
    let mut out = String::new();
    for check in checks {
        let name = match &check.identity {
            Some(identity) => format!("{} [{identity}]", check.name),
            None => check.name.to_owned(),
        };
        let _ = writeln!(out, "{:<4}  {name}: {}", check.status.label(), check.detail);
        if let Some(fix) = &check.fix {
            let _ = writeln!(out, "      fix: {fix}");
        }
    }
    let count = |status| checks.iter().filter(|c| c.status == status).count();
    let _ = writeln!(
        out,
        "{} checks: {} ok, {} warnings, {} failed, {} skipped",
        checks.len(),
        count(Status::Ok),
        count(Status::Warn),
        count(Status::Fail),
        count(Status::Skip)
    );
    out
}

/// The checks as JSON: `{"status": <overall>, "checks": [...]}`.
pub(crate) fn json(checks: &[Check]) -> String {
    let value = serde_json::json!({
        "status": overall(checks),
        "checks": checks,
    });
    let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(dir: &Path, settings: Option<&str>, days: u64) -> Check {
        if let Some(text) = settings {
            std::fs::write(dir.join("settings.json"), text).unwrap();
        }
        retention(dir, Duration::from_hours(days * 24))
    }

    #[test]
    fn auto_memory_names_the_repository_s_memory_directory() {
        let config = tempfile::tempdir().unwrap();
        let root = Path::new("/fixture/repo-a");
        assert_eq!(project_dir_name(Path::new("C:/src/app")), "C--src-app");
        let absent = auto_memory("a", config.path(), root);
        assert_eq!(absent.status, Status::Ok);
        assert!(absent.detail.contains("no auto memory"), "{absent:?}");
        assert!(absent.fix.is_none());
        let dir = config
            .path()
            .join("projects")
            .join(project_dir_name(root))
            .join("memory");
        std::fs::create_dir_all(&dir).unwrap();
        let present = auto_memory("a", config.path(), root);
        assert!(
            present.detail.contains(&dir.display().to_string()),
            "{present:?}"
        );
        assert!(present.fix.is_some(), "{present:?}");
    }

    #[test]
    fn the_notify_hook_check_names_a_hook_of_another_identity() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let exe = dir.path().join("bosun.exe");
        std::fs::write(&exe, "").unwrap();
        let exe_text = exe.to_string_lossy().replace('\\', "/");
        let command = |identity: &str| format!("\"{exe_text}\" hook claude --identity {identity}");
        let write = |value: &serde_json::Value| std::fs::write(&file, value.to_string()).unwrap();
        let check = || notify_hook("test", dir.path());

        // No file, and a file without the hook: ok, with the fix.
        let absent = check();
        assert_eq!(absent.status, Status::Ok, "{absent:?}");
        assert!(absent.detail.contains("not installed"), "{absent:?}");
        assert_eq!(
            absent.fix.as_deref(),
            Some("bosun hook install --identity test")
        );
        write(&serde_json::json!({"cleanupPeriodDays": 90}));
        assert!(check().detail.contains("not installed"));

        let full = hook::install(serde_json::json!({}), &command("test")).unwrap();
        write(&full);
        let ok = check();
        assert_eq!(ok.status, Status::Ok, "{ok:?}");
        assert_eq!(
            ok.detail,
            "installed (UserPromptSubmit, Notification, Stop, PreToolUse, SessionStart)"
        );

        // Another identity's hook.
        write(&hook::install(serde_json::json!({}), &command("other")).unwrap());
        let other = check();
        assert_eq!(other.status, Status::Warn, "{other:?}");
        assert!(other.detail.contains("other"), "{other:?}");

        // Some events only.
        let mut partial = full.clone();
        partial["hooks"].as_object_mut().unwrap().remove("Stop");
        write(&partial);
        let some = check();
        assert_eq!(some.status, Status::Warn, "{some:?}");
        assert!(some.detail.contains("Stop"), "{some:?}");
        // The four events of an install before `SessionStart` (#208): install again.
        let mut four = full.clone();
        four["hooks"]
            .as_object_mut()
            .unwrap()
            .remove("SessionStart");
        write(&four);
        let older = check();
        assert_eq!(older.status, Status::Warn, "{older:?}");
        assert!(older.detail.contains("lacks SessionStart"), "{older:?}");
        assert!(
            older.fix.as_deref().unwrap().starts_with("install again"),
            "{older:?}"
        );

        // A path that is gone.
        let gone = command("test").replace("bosun.exe", "gone.exe");
        write(&hook::install(serde_json::json!({}), &gone).unwrap());
        let moved = check();
        assert_eq!(moved.status, Status::Warn, "{moved:?}");
        assert!(moved.detail.contains("does not exist"), "{moved:?}");

        // Not JSON.
        std::fs::write(&file, "{ nope").unwrap();
        assert_eq!(check().status, Status::Warn);
    }

    #[test]
    fn retention_compares_cleanup_period_days_with_the_window() {
        let dir = tempfile::tempdir().unwrap();
        // Absent file: the default of 30 days.
        assert_eq!(check(dir.path(), None, 30).status, Status::Ok);
        assert_eq!(check(dir.path(), None, 31).status, Status::Warn);
        // Absent key.
        assert_eq!(check(dir.path(), Some("{}"), 31).status, Status::Warn);
        let short = check(dir.path(), Some(r#"{"cleanupPeriodDays": 7}"#), 14);
        assert_eq!(short.status, Status::Warn, "{short:?}");
        assert!(
            short
                .fix
                .as_deref()
                .unwrap()
                .contains("\"cleanupPeriodDays\": 14"),
            "{short:?}"
        );
        let long = check(dir.path(), Some(r#"{"cleanupPeriodDays": 90}"#), 60);
        assert_eq!(long.status, Status::Ok, "{long:?}");
        for bad in ["not json", r#"{"cleanupPeriodDays": "a week"}"#] {
            assert_eq!(
                check(dir.path(), Some(bad), 1).status,
                Status::Warn,
                "{bad}"
            );
        }
        // A window of part of a day rounds up.
        assert_eq!(days(Duration::from_hours(12)), 1);
    }

    #[test]
    fn the_login_check_runs_gh_under_the_identity_s_directory_only() {
        let path = DaemonPath {
            path: Some("tools".into()),
            source: "a test",
        };
        let command = login_command(
            Path::new("gh"),
            "github.example",
            Path::new("gh-dir"),
            &path,
        );
        let envs: Vec<_> = command.get_envs().collect();
        let value = |key: &str| {
            envs.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        for var in GH_OVERRIDES {
            assert_eq!(value(var), Some(None), "{var} is removed");
        }
        assert_eq!(value("GH_CONFIG_DIR"), Some(Some("gh-dir".to_owned())));
        assert_eq!(value("PATH"), Some(Some("tools".to_owned())));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args[..4],
            ["api", "graphql", "--hostname", "github.example"]
        );

        let check = |answer| login_check("work", "me", "github.com", Path::new("d"), answer);
        assert_eq!(check(Ok("ME".to_owned())).status, Status::Ok);
        assert_eq!(check(Ok("other".to_owned())).status, Status::Fail);
        assert_eq!(check(Ok(String::new())).status, Status::Fail);
        assert_eq!(check(Err("offline".to_owned())).status, Status::Fail);
    }

    #[test]
    fn a_stop_hook_is_found_in_either_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let claude = root.join(".claude");
        // No `.claude` directory at all.
        assert_eq!(stop_hook("app", root).status, Status::Ok);
        std::fs::create_dir_all(&claude).unwrap();
        let hook = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "loop"}]}]}}"#;
        for (settings, local, status) in [
            (Some("{}"), None, Status::Ok),
            (Some(r#"{"hooks": {"PreToolUse": [{}]}}"#), None, Status::Ok),
            (Some(r#"{"hooks": {"Stop": []}}"#), None, Status::Ok),
            (Some(r#"{"hooks": {"Stop": null}}"#), None, Status::Ok),
            (Some(hook), None, Status::Warn),
            (None, Some(hook), Status::Warn),
            (Some("not json"), None, Status::Warn),
        ] {
            for (file, text) in [("settings.json", settings), ("settings.local.json", local)] {
                let path = claude.join(file);
                match text {
                    Some(text) => std::fs::write(&path, text).unwrap(),
                    None => {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            let check = stop_hook("app", root);
            assert_eq!(check.status, status, "{settings:?} {local:?}: {check:?}");
            if status == Status::Warn {
                assert!(check.fix.is_some(), "{check:?}");
            }
        }
        assert_eq!(stop_hook("app", &root.join("absent")).status, Status::Skip);
    }

    /// #9: `notify` names each channel of the identity, its kind and whether its secret is
    /// present, and fails a channel whose secret is missing, with the fix; no channel is ok,
    /// and a daemon that did not answer skips it (`mutant_doctor_notify_secret_unchecked`
    /// reports every channel ok).
    #[test]
    fn the_notify_check_names_each_channel_and_whether_its_secret_is_present() {
        let channel = |name: &str, present: bool| bosun_api::ChannelView {
            name: name.to_owned(),
            kind: "fake".to_owned(),
            params: BTreeMap::new(),
            events: vec!["needs_you".to_owned()],
            min_gap_s: 60,
            secret_entry: format!("notify/a/{name}"),
            secret_present: present,
            last_sent_ms: None,
        };
        let list = Channels {
            identity: "a".to_owned(),
            channels: vec![channel("ops", true), channel("pager", false)],
        };
        let checks = notify("a", Some(Ok(list)));
        assert_eq!(checks.len(), 2, "{checks:?}");
        let (ops, pager) = (&checks[0], &checks[1]);
        assert_eq!(ops.status, Status::Ok, "{ops:?}");
        assert_eq!(ops.identity.as_deref(), Some("a"));
        assert!(
            ops.detail.contains("ops") && ops.detail.contains("fake"),
            "{ops:?}"
        );
        assert!(ops.detail.contains("secret present"), "{ops:?}");
        assert_eq!(pager.status, Status::Fail, "{pager:?}");
        assert!(pager.detail.contains("pager"), "{pager:?}");
        assert!(
            pager
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("bosun notify remove pager")
                    && f.contains("bosun notify add pager")),
            "{pager:?}"
        );

        let none = notify(
            "a",
            Some(Ok(Channels {
                identity: "a".to_owned(),
                channels: Vec::new(),
            })),
        );
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].status, Status::Ok);
        assert_eq!(none[0].detail, "no channels");

        let down = notify("a", None);
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].status, Status::Skip);
        assert_eq!(down[0].identity.as_deref(), Some("a"));
    }

    /// #131: `daemon_gh` fails, with the identity, the daemon's reason and `bosun install` as
    /// the fix, when the daemon could not start its `gh`; it warns for a daemon that does not
    /// know `doctor.probe` (`mutant_doctor_daemon_gh_ignored` makes it ok whatever the answer).
    /// `ingest_format` (#6) warns when more than 1% of the usage lines billed nothing or of
    /// the lines are of unknown record types, and says to reingest with the newest bosun
    /// (`mutant_doctor_ingest_format_ignored` makes it ok whatever the counts).
    #[test]
    fn the_ingest_format_check_warns_above_the_share() {
        let status = |lines: u64, unknown: u64, usage: u64, unbilled: u64| IngestStatus {
            identity: "a".to_owned(),
            database: "bosun.db".to_owned(),
            transcripts: "projects".to_owned(),
            files: 1,
            size: bosun_api::Wide(0),
            parsed: bosun_api::Wide(0),
            parsed_since_start: bosun_api::Wide(0),
            last_pass: bosun_api::LastPass::Pending,
            drift: bosun_api::IngestDrift {
                counted_files: 1,
                lines,
                unknown,
                usage,
                unbilled,
                ..bosun_api::IngestDrift::default()
            },
        };
        let clean = ingest_format("a", &status(1000, 0, 400, 0));
        assert_eq!(clean.status, Status::Ok, "{clean:?}");
        assert_eq!(clean.identity.as_deref(), Some("a"));
        let at = ingest_format("a", &status(1000, 0, 400, 4));
        assert_eq!(at.status, Status::Ok, "exactly 1% is ok: {at:?}");

        let above = ingest_format("a", &status(1000, 0, 400, 5));
        assert_eq!(above.status, Status::Warn, "{above:?}");
        assert!(above.detail.contains("5 of 400"), "{above:?}");
        assert!(
            above
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("bosun reingest")),
            "{above:?}"
        );
        let unknown = ingest_format("a", &status(100, 2, 0, 0));
        assert_eq!(unknown.status, Status::Warn, "{unknown:?}");
        assert!(unknown.detail.contains("2 of 100"), "{unknown:?}");

        let mut none = status(0, 0, 0, 0);
        none.drift = bosun_api::IngestDrift::default();
        let none = ingest_format("a", &none);
        assert_eq!(none.status, Status::Ok, "{none:?}");
        assert!(none.detail.contains("nothing counted yet"), "{none:?}");
    }

    #[test]
    fn the_daemon_gh_check_fails_when_the_daemon_cannot_start_gh() {
        let probe = |ok: bool, detail: &str| ProbeResult {
            identity: "a".to_owned(),
            program: "gh".to_owned(),
            ok,
            detail: detail.to_owned(),
        };
        let failed = daemon_gh(
            "a",
            Ok(probe(false, "gh --version ended with exit code 3: gone")),
        );
        assert_eq!(failed.status, Status::Fail, "{failed:?}");
        assert_eq!(failed.identity.as_deref(), Some("a"));
        assert!(failed.detail.contains("exit code 3: gone"), "{failed:?}");
        assert!(
            failed
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("bosun install")),
            "{failed:?}"
        );

        let ran = daemon_gh("a", Ok(probe(true, "gh version 2.0.0 (demo)")));
        assert_eq!(ran.status, Status::Ok, "{ran:?}");
        assert!(ran.detail.contains("gh version 2.0.0 (demo)"), "{ran:?}");

        let unknown = daemon_gh(
            "a",
            Err(Error::Rpc(bosun_api::rpc::ErrorObject::new(
                code::METHOD_NOT_FOUND,
                "no method doctor.probe",
            ))),
        );
        assert_eq!(unknown.status, Status::Warn, "{unknown:?}");

        assert_eq!(overall(&[ran, unknown, failed]), Status::Fail);
    }

    /// #186: what the daemon serves against the file, through `served_config` alone (no
    /// endpoint is opened).
    #[test]
    fn the_doctor_names_what_waits_for_the_next_daemon_start() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for sub in ["claude", "claude-other", "demo", "beta"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        let board = d.join("board.toml");
        let text = format!(
            "[identity.test]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\n\
             [identity.other]\nclaude_config_dir = '{}'\ndatabase = '{}'\n\n\
             [repo.demo]\npath = '{}'\nidentity = 'test'\n\
             queue = {{ kind = 'local_file', file = '{}' }}\nmodel = 'opus'\n\n\
             [repo.beta]\npath = '{}'\nidentity = 'test'\n\
             queue = {{ kind = 'board' }}\nmodel = 'opus'\n",
            d.join("claude").display(),
            d.join("test.db").display(),
            d.join("claude-other").display(),
            d.join("other.db").display(),
            d.join("demo").display(),
            board.display(),
            d.join("beta").display(),
        );
        let config = bosun_config::parse(&text, &NoProbe).unwrap();
        let overview = |repo: &str, queue: &str, source: Option<String>| RepoOverview {
            repo: repo.to_owned(),
            path: config.repos[repo].path.display().to_string(),
            queue: queue.to_owned(),
            queue_source: source,
            state: "idle".to_owned(),
            hold: None,
            tripped: None,
            current: None,
            last_verdict: None,
            waiting: Vec::new(),
            priority: 0,
            slot: None,
        };
        let drift = overview("demo", "local_file", Some("moved.toml".to_owned()));
        let served = BTreeMap::from([
            ("other".to_owned(), Err(NOT_SERVED.to_owned())),
            ("test".to_owned(), Ok(vec![drift])),
        ]);
        let checks = served_config(&config, &served);
        assert!(
            checks.iter().all(|c| c.status == Status::Warn
                && c.detail.contains("next daemon start")
                && c.fix.is_some()),
            "{checks:#?}"
        );
        let details: Vec<&str> = checks.iter().map(|c| c.detail.as_str()).collect();
        assert_eq!(checks.len(), 3, "{details:#?}");
        for named in [
            "repository beta is added",
            "repository demo: its queue changed",
            "identity other is added",
        ] {
            assert!(
                details.iter().any(|d| d.starts_with(named)),
                "{named}: {details:#?}"
            );
        }

        let matching = BTreeMap::from([
            ("other".to_owned(), Ok(Vec::new())),
            (
                "test".to_owned(),
                Ok(vec![
                    overview("beta", "board", None),
                    overview("demo", "local_file", Some(board.display().to_string())),
                ]),
            ),
        ]);
        let checks = served_config(&config, &matching);
        assert_eq!(checks.len(), 1, "{checks:#?}");
        assert_eq!(checks[0].status, Status::Ok, "{checks:#?}");

        // With `--identity test` only `test` is asked: a repository it serves that the file
        // now gives to `other` is named all the same, once.
        let beta = d.join("beta").display().to_string();
        let moved_away = text.replace(
            &format!("path = '{beta}'\nidentity = 'test'\n"),
            &format!("path = '{beta}'\nidentity = 'other'\n"),
        );
        let config = bosun_config::parse(&moved_away, &NoProbe).unwrap();
        assert_eq!(config.repos["beta"].identity, "other");
        let only_test = BTreeMap::from([(
            "test".to_owned(),
            Ok(vec![
                overview("beta", "board", None),
                overview("demo", "local_file", Some(board.display().to_string())),
            ]),
        )]);
        let checks = served_config(&config, &only_test);
        let details: Vec<&str> = checks.iter().map(|c| c.detail.as_str()).collect();
        assert_eq!(
            details,
            ["repository beta: its identity changed: takes effect at the next daemon start"],
            "{checks:#?}"
        );
        // Both asked: it is named once.
        let both = BTreeMap::from([
            ("other".to_owned(), Ok(Vec::new())),
            ("test".to_owned(), only_test["test"].clone()),
        ]);
        assert_eq!(served_config(&config, &both).len(), 1);
    }

    /// #192: a call that times out leaves its reply unread on the connection, so the client
    /// is dropped and nothing more is asked on it (the next call would read that reply as its
    /// own and fail).
    #[tokio::test]
    async fn a_call_that_times_out_drops_its_connection() {
        use bosun_api::rpc::{Request, Response};
        use bosun_api::{API_VERSION, HelloResult};
        use bosun_client::framing;

        let (near, far) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(far);
            let mut read = tokio::io::BufReader::new(read);
            while let Ok(Some(line)) = framing::read_line(&mut read).await {
                let request: Request = serde_json::from_str(&line).unwrap();
                let id = request.id.clone().unwrap();
                let result = if request.method == "hello" {
                    serde_json::to_value(HelloResult {
                        api_version: API_VERSION,
                        daemon_version: "0.0.0".to_owned(),
                        pid: 1,
                    })
                    .unwrap()
                } else {
                    // Every probe is answered late.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    serde_json::to_value(ProbeResult {
                        identity: "test".to_owned(),
                        ok: true,
                        program: "gh".to_owned(),
                        detail: "gh version 0.0.0".to_owned(),
                    })
                    .unwrap()
                };
                let response = Response::result(id, result);
                if framing::write_message(&mut write, &response).await.is_err() {
                    return;
                }
            }
        });
        let mut client = Some(Client::over(Box::new(near)).await.unwrap());
        let params = IdentityParams {
            identity: "test".to_owned(),
        };
        let limit = Duration::from_millis(100);
        let first = ask::<method::DoctorProbe>(&mut client, limit, &params).await;
        assert!(matches!(first, Some(Err(Error::Timeout))), "{first:?}");
        assert!(client.is_none(), "the connection is dropped");
        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = ask::<method::DoctorProbe>(&mut client, limit, &params).await;
        assert!(second.is_none(), "nothing more is asked: {second:?}");
    }

    #[test]
    fn the_overall_status_is_the_worst() {
        let ok = Check::ok("a", "");
        let warn = Check::warn("b", "", "");
        let fail = Check::fail("c", "", "");
        let skip = Check::skip("d", "");
        assert_eq!(overall(&[ok.clone(), skip.clone()]), Status::Ok);
        assert_eq!(overall(&[ok.clone(), warn.clone()]), Status::Warn);
        assert_eq!(overall(&[warn, fail, ok, skip]), Status::Fail);
    }

    /// A configuration of identity `test`, with `extra` lines (`codex_home = ...`) in its table.
    fn codex_config(d: &Path, extra: &str) -> Config {
        bosun_config::parse(&codex_identity(d, "test", extra), &NoProbe).unwrap()
    }

    fn codex_identity(d: &Path, name: &str, extra: &str) -> String {
        std::fs::create_dir_all(d.join("claude")).unwrap();
        format!(
            "[identity.{name}]\nclaude_config_dir = '{}'\ndatabase = '{}'\n{extra}\n",
            d.join("claude").display(),
            d.join(format!("{name}.db")).display(),
        )
    }

    /// Identities `x` and `y`, both with checkouts and worktrees outside the profile.
    fn codex_reads_config(profile: &Path, other_disk: &Path) -> Config {
        let mut text = codex_identity(
            &profile.join("x"),
            "x",
            &format!("codex_home = '{}'", profile.join("x/codex").display()),
        );
        text.push_str(&codex_identity(&profile.join("y"), "y", ""));
        for name in ["x", "y"] {
            writeln!(
                text,
                "[repo.{name}]\npath = '{}'\nidentity = '{name}'\nworktree = {{ root = '{}' }}",
                other_disk.join(format!("{name}-repo")).display(),
                other_disk.join(format!("{name}-worktrees")).display(),
            )
            .unwrap();
        }
        bosun_config::parse(&text, &NoProbe).unwrap()
    }

    /// A double of `codex` in `dir`: `--version` prints `codex-cli <version>`, anything else
    /// sleeps `seconds` (finite, so a test that waits for it ends) and exits 0. Never the real
    /// `codex`.
    fn codex_double(dir: &Path, version: &str, seconds: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        if cfg!(windows) {
            let file = dir.join("codex.cmd");
            let pings = seconds + 1;
            std::fs::write(
                &file,
                format!(
                    "@echo off\r\nif \"%~1\"==\"--version\" (\r\n  echo codex-cli {version}\r\n  \
                     exit /b 0\r\n)\r\n\"%SystemRoot%\\System32\\PING.EXE\" -n {pings} \
                     127.0.0.1 >nul\r\nexit /b 0\r\n"
                ),
            )
            .unwrap();
            file
        } else {
            let file = dir.join("codex");
            std::fs::write(
                &file,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"codex-cli {version}\"; \
                     exit 0; fi\n/bin/sleep {seconds}\n"
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            file
        }
    }

    fn on(dir: &Path) -> DaemonPath {
        DaemonPath {
            path: Some(dir.as_os_str().to_owned()),
            source: "a test",
        }
    }

    fn named<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} in {checks:?}"))
    }

    #[test]
    fn a_codex_identity_is_told_what_it_can_read_of_another() {
        let profile = tempfile::tempdir().unwrap();
        let other_disk = tempfile::tempdir().unwrap();
        let mut config = codex_reads_config(profile.path(), other_disk.path());
        let y = config.identities.get_mut("y").unwrap();
        y.database = other_disk.path().join("y.db");
        let gh = other_disk.path().join("gh-y");
        y.gh_config_dir = Some(gh.clone());
        let expected = format!(
            "a Codex session of x can read: identity.y.database {}; identity.y.gh_config_dir {}",
            y.database.display(),
            gh.display(),
        );

        let check = codex_reads("x", &config, Some(profile.path()), true);
        assert_eq!(check.name, "codex_reads");
        assert_eq!(check.status, Status::Warn);
        assert_eq!(check.detail, expected);
        assert_eq!(
            check.fix.unwrap(),
            format!(
                "move them under {} (closed to Codex's sandbox user), or give x no Codex preset on this machine; bosun does not enforce this (#302)",
                profile.path().display(),
            ),
        );
    }

    #[test]
    fn nothing_outside_the_profile_is_ok() {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path().join("profile");
        let other_disk = tempfile::tempdir().unwrap();
        let mut config = codex_reads_config(&profile, other_disk.path());
        config.identities.get_mut("y").unwrap().gh_config_dir =
            Some(home.path().join("PROFILE/gh"));

        let check = codex_reads("x", &config, Some(&profile), true);
        assert_eq!(check.status, Status::Ok, "{check:?}");
        assert_eq!(
            check.detail,
            format!(
                "nothing of another identity lies outside {}",
                profile.display()
            ),
        );
        assert!(check.fix.is_none());
    }

    #[test]
    fn its_own_credentials_outside_the_profile_are_named() {
        let profile = tempfile::tempdir().unwrap();
        let other_disk = tempfile::tempdir().unwrap();
        let mut config = codex_reads_config(profile.path(), other_disk.path());
        let x = config.identities.get_mut("x").unwrap();
        let gh = other_disk.path().join("gh-x");
        x.gh_config_dir = Some(gh.clone());
        x.database = other_disk.path().join("x.db");
        x.claude_config_dir = other_disk.path().join("claude-x");
        x.git_config = Some(other_disk.path().join("gitconfig-x"));

        let check = codex_reads("x", &config, Some(profile.path()), true);
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.detail,
            format!(
                "a Codex session of x can read: identity.x.gh_config_dir {}",
                gh.display()
            ),
        );
    }

    #[test]
    fn a_sibling_of_the_profile_is_outside_it() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("home/ann");
        let sibling = dir.path().join("home/anna");
        let mut config = codex_reads_config(&profile, &sibling);
        let gh = sibling.join("gh-y");
        config.identities.get_mut("y").unwrap().gh_config_dir = Some(gh.clone());

        let check = codex_reads("x", &config, Some(&profile), true);
        assert_eq!(check.status, Status::Warn, "{check:?}");
        assert_eq!(
            check.detail,
            format!(
                "a Codex session of x can read: identity.y.gh_config_dir {}",
                gh.display()
            ),
        );
    }

    #[test]
    fn more_than_ten_paths_are_counted_not_listed() {
        let profile = tempfile::tempdir().unwrap();
        let other_disk = tempfile::tempdir().unwrap();
        let mut text = codex_identity(
            profile.path(),
            "x",
            &format!("codex_home = '{}'", profile.path().join("codex").display()),
        );
        let mut expected = Vec::new();
        for name in ["a", "b"] {
            let d = other_disk.path().join(name);
            text.push_str(&codex_identity(
                &d,
                name,
                &format!(
                    "codex_home = '{}'\ngh_config_dir = '{}'\ngit_config = '{}'\nssh_key = '{}'",
                    d.join("codex").display(),
                    d.join("gh").display(),
                    d.join("gitconfig").display(),
                    d.join("key").display(),
                ),
            ));
            expected.extend([
                format!(
                    "identity.{name}.database {}",
                    d.join(format!("{name}.db")).display()
                ),
                format!(
                    "identity.{name}.claude_config_dir {}",
                    d.join("claude").display()
                ),
                format!("identity.{name}.codex_home {}", d.join("codex").display()),
                format!("identity.{name}.gh_config_dir {}", d.join("gh").display()),
            ]);
            if name == "a" {
                expected.extend([
                    format!("identity.a.git_config {}", d.join("gitconfig").display()),
                    format!("identity.a.ssh_key {}", d.join("key").display()),
                ]);
            }
        }
        expected.push("and 2 more".to_owned());
        let config = bosun_config::parse(&text, &NoProbe).unwrap();

        let check = codex_reads("x", &config, Some(profile.path()), true);
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.detail,
            format!("a Codex session of x can read: {}", expected.join("; "))
        );
    }

    #[test]
    fn another_platform_is_reported_unmeasured() {
        let profile = tempfile::tempdir().unwrap();
        let other_disk = tempfile::tempdir().unwrap();
        let mut config = codex_reads_config(profile.path(), other_disk.path());
        config.identities.get_mut("y").unwrap().database = other_disk.path().join("y.db");

        for (profile, windows) in [(Some(profile.path()), false), (None, true)] {
            let check = codex_reads("x", &config, profile, windows);
            assert_eq!(check.status, Status::Warn);
            assert_eq!(
                check.detail,
                "not measured on this platform; assume a Codex session of x reads every file you can"
            );
            assert_eq!(
                check.fix.as_deref(),
                Some("give x no Codex preset on this machine; bosun does not enforce this (#302)")
            );
        }
    }

    #[test]
    fn an_identity_without_codex_gets_no_reads_check() {
        let profile = tempfile::tempdir().unwrap();
        let other_disk = tempfile::tempdir().unwrap();
        let config = codex_reads_config(profile.path(), other_disk.path());
        let path = on(other_disk.path());
        let checks = codex(
            &config,
            None,
            &path,
            Some(profile.path()),
            Duration::from_secs(1),
        );
        let reads: Vec<_> = checks
            .iter()
            .filter(|check| check.name == "codex_reads")
            .collect();
        assert_eq!(reads.len(), 1, "{checks:?}");
        assert_eq!(reads[0].identity.as_deref(), Some("x"));
        assert!(
            checks
                .windows(2)
                .any(|pair| pair[0].name == "codex_sandbox" && pair[1].name == "codex_reads")
        );

        let checks = codex(
            &config,
            Some("y"),
            &path,
            Some(profile.path()),
            Duration::from_secs(1),
        );
        assert!(checks.is_empty(), "{checks:?}");
    }

    /// `mutant_doctor_codex_login_ignored` makes a Codex home without `auth.json` ok.
    #[test]
    fn a_codex_identity_without_auth_json_fails_with_the_login_fix() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        let config = codex_config(dir.path(), &format!("codex_home = '{}'", home.display()));
        let tools = dir.path().join("tools");
        codex_double(&tools, CODEX_TESTED_VERSION, 0);

        let checks = codex(
            &config,
            None,
            &on(&tools),
            Some(dir.path()),
            Duration::from_secs(30),
        );
        let login = named(&checks, "codex_home");
        assert_eq!(login.status, Status::Fail, "{login:?}");
        assert_eq!(login.identity.as_deref(), Some("test"));
        let fix = login.fix.as_deref().unwrap();
        assert!(
            fix.contains(&format!("CODEX_HOME={} codex login", home.display())),
            "{login:?}"
        );

        std::fs::write(home.join("auth.json"), "{}").unwrap();
        let checks = codex(
            &config,
            None,
            &on(&tools),
            Some(dir.path()),
            Duration::from_secs(30),
        );
        assert_eq!(
            named(&checks, "codex_home").status,
            Status::Ok,
            "{checks:?}"
        );
        assert_eq!(named(&checks, "codex").status, Status::Ok, "{checks:?}");
        assert_eq!(
            named(&checks, "codex_version").status,
            Status::Ok,
            "{checks:?}"
        );
        let sandbox = named(&checks, "codex_sandbox");
        assert_eq!(sandbox.status, Status::Ok, "{sandbox:?}");

        // Without codex on the PATH the program fails, and the probe is skipped.
        let checks = codex(
            &config,
            None,
            &on(&dir.path().join("none")),
            Some(dir.path()),
            Duration::from_secs(1),
        );
        assert_eq!(named(&checks, "codex").status, Status::Fail, "{checks:?}");
        assert_eq!(named(&checks, "codex_sandbox").status, Status::Skip);
    }

    #[test]
    fn the_sandbox_probe_reports_each_program() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        let config = codex_config(
            dir.path(),
            &format!(
                "codex_home = '{}'\ncodex_probe = ['typos', 'formatter']",
                home.display()
            ),
        );
        let tools = dir.path().join("tools");
        let codex = codex_double(&tools, CODEX_TESTED_VERSION, 0);
        let sandbox_tools = tools.join("sandbox-tools");
        std::fs::create_dir(&sandbox_tools).unwrap();
        for name in ["git", "cargo", "formatter"] {
            if cfg!(windows) {
                std::fs::write(
                    sandbox_tools.join(format!("{name}.cmd")),
                    "@echo off\r\nif \"%~1\"==\"--version\" exit /b 0\r\nexit /b 1\r\n",
                )
                .unwrap();
            } else {
                let tool = sandbox_tools.join(name);
                std::fs::write(&tool, "#!/bin/sh\n[ \"$1\" = --version ]\n").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                        .unwrap();
                }
            }
        }
        let fake = if cfg!(windows) {
            format!(
                "@echo off\r\nif \"%~1\"==\"--version\" (\r\n echo codex-cli {CODEX_TESTED_VERSION}\r\n exit /b 0\r\n)\r\n\
                 if not \"%~1\"==\"sandbox\" exit /b 2\r\ncd /d \"%~5\" || exit /b 2\r\n\
                 set \"PATH=%~dp0sandbox-tools\"\r\nshift\r\nshift\r\nshift\r\nshift\r\nshift\r\nshift\r\n\
                 \"%SystemRoot%\\System32\\cmd.exe\" %2 %3 %4 %5\r\nexit /b %errorlevel%\r\n"
            )
        } else {
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli {CODEX_TESTED_VERSION}'; exit 0; fi\n\
                 [ \"$1\" = sandbox ] || exit 2\ncd \"$5\" || exit 2\nshift 6\n\
                 export PATH=\"${{0%/*}}/sandbox-tools\"\nexec \"$@\"\n"
            )
        };
        std::fs::write(codex, fake).unwrap();

        let checks = super::codex(
            &config,
            None,
            &on(&tools),
            Some(dir.path()),
            Duration::from_secs(10),
        );
        assert_eq!(
            named(&checks, "codex_sandbox").status,
            Status::Ok,
            "{checks:?}"
        );
        let probes: Vec<_> = checks
            .iter()
            .filter(|c| c.name == "codex_sandbox_tool")
            .collect();
        assert_eq!(probes.len(), 4, "{checks:?}");
        for name in ["git", "cargo", "formatter"] {
            assert!(
                probes
                    .iter()
                    .any(|c| c.status == Status::Ok && c.detail == format!("{name} runs")),
                "{checks:?}"
            );
        }
        let missing = probes.iter().find(|c| c.status == Status::Warn).unwrap();
        assert_eq!(missing.identity.as_deref(), Some("test"));
        assert!(
            missing.detail.contains("typos --version failed"),
            "{missing:?}"
        );
        assert!(
            missing.detail.matches("typos").count() >= 2,
            "the program's error: {missing:?}"
        );
        assert!(
            missing
                .fix
                .as_deref()
                .unwrap()
                .contains("outside the user profile")
        );
    }

    #[test]
    fn an_unexpected_codex_version_warns() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let codex = codex_double(&tools, "0.171.0", 0);
        let mut command = program_command(&codex, &on(&tools));
        command.arg("--version");
        let check = codex_version(&codex, run_bounded(command, Some(CODEX_VERSION_TIMEOUT)).0);
        assert_eq!(check.status, Status::Warn, "{check:?}");
        assert!(check.detail.contains("0.171.0"), "{check:?}");
        assert!(check.detail.contains(CODEX_TESTED_VERSION), "{check:?}");
        assert!(check.fix.is_some());

        let tested = Ran::Exited {
            success: true,
            status: "exit status: 0".to_owned(),
            stdout: format!("codex-cli {CODEX_TESTED_VERSION}"),
            stderr: String::new(),
        };
        assert_eq!(codex_version(&codex, tested).status, Status::Ok);
    }

    /// A child that starts a grandchild, which inherits its pipes and outlives it by far, then
    /// exits: the run ends within its limit with what the child wrote, not when the grandchild
    /// lets go of the pipes (#311; `mutant_doctor_unbounded_join` waits for the readers however
    /// long: the grandchild's whole 20 seconds).
    #[test]
    fn a_grandchild_holding_the_pipes_does_not_hang_the_doctor() {
        let dir = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) {
            let file = dir.path().join("leaves.cmd");
            std::fs::write(
                &file,
                "@echo off\r\nstart \"\" /b \"%SystemRoot%\\System32\\PING.EXE\" -n 21 \
                 127.0.0.1\r\necho from-the-child\r\nexit /b 0\r\n",
            )
            .unwrap();
            file
        } else {
            let file = dir.path().join("leaves");
            std::fs::write(
                &file,
                "#!/bin/sh\n/bin/sleep 20 &\necho from-the-child\nexit 0\n",
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            file
        };
        #[allow(clippy::disallowed_methods, reason = "a test's own child")]
        let command = Command::new(&program);
        let limit = Duration::from_secs(3);
        let (ran, took) = run_bounded(command, Some(limit));
        assert!(
            took < Duration::from_secs(10),
            "the run waited for the grandchild: {took:?}"
        );
        let Ran::Exited {
            success, stdout, ..
        } = ran
        else {
            panic!("the child did not exit: {ran:?} after {took:?}");
        };
        assert!(success);
        assert!(stdout.contains("from-the-child"), "{stdout}");
    }

    /// A child that writes far more than a pipe holds ends when it is done: its pipes are read
    /// while it runs, so it never blocks on a full one until the limit kills it.
    #[test]
    fn a_chatty_child_is_drained_and_ends_before_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let line = "0123456789".repeat(10);
        let program = if cfg!(windows) {
            let file = dir.path().join("chatty.cmd");
            std::fs::write(
                &file,
                format!(
                    "@echo off\r\nfor /L %%i in (1,1,4000) do (\r\n  echo {line}\r\n  \
                     echo {line} 1>&2\r\n)\r\nexit /b 0\r\n"
                ),
            )
            .unwrap();
            file
        } else {
            let file = dir.path().join("chatty");
            std::fs::write(
                &file,
                format!(
                    "#!/bin/sh\ni=0\nwhile [ $i -lt 4000 ]; do echo {line}; echo {line} >&2; \
                     i=$((i+1)); done\n"
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            file
        };
        #[allow(clippy::disallowed_methods, reason = "a test's own child")]
        let command = Command::new(&program);
        let limit = Duration::from_secs(60);
        let (ran, took) = run_bounded(command, Some(limit));
        let Ran::Exited {
            success, stdout, ..
        } = ran
        else {
            panic!("the child did not exit: {ran:?} after {took:?}");
        };
        assert!(success);
        assert_eq!(stdout.lines().count(), 4000);
        assert!(took < limit, "{took:?}");
    }

    /// `mutant_doctor_codex_probe_unbounded` waits for the double's whole sleep, which then
    /// ends well and makes the check ok.
    #[test]
    fn a_sandbox_probe_over_the_limit_warns_and_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        let tools = dir.path().join("tools");
        let codex = codex_double(&tools, CODEX_TESTED_VERSION, 20);

        let started = Instant::now();
        let work = dir.path().join("bosun-work").join("test");
        let checks = sandbox_probe(
            &codex,
            &home,
            &work,
            &on(&tools),
            Duration::from_secs(1),
            &BTreeSet::new(),
        );
        let check = named(&checks, "codex_sandbox");
        let took = started.elapsed();
        assert_eq!(check.status, Status::Warn, "{check:?}");
        assert!(check.detail.contains("was killed"), "{check:?}");
        let fix = check.fix.as_deref().unwrap();
        assert!(
            fix.contains("codex sandbox -P :workspace -C") && fix.contains("by hand"),
            "{check:?}"
        );
        assert!(
            took < Duration::from_secs(15),
            "the probe was not stopped at its limit: {took:?}"
        );
    }

    #[test]
    fn an_identity_without_codex_gets_no_codex_checks() {
        let dir = tempfile::tempdir().unwrap();
        let config = codex_config(dir.path(), "");
        let tools = dir.path().join("tools");
        codex_double(&tools, CODEX_TESTED_VERSION, 0);
        let checks = codex(
            &config,
            None,
            &on(&tools),
            Some(dir.path()),
            Duration::from_secs(1),
        );
        assert!(checks.is_empty(), "{checks:?}");
    }
}
