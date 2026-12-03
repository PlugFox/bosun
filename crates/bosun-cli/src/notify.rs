//! `bosun notify` (#9, the decision on channels): an identity's notification channels, through
//! the `notify.channel.*` methods, and Telegram command worker health.
//!
//! ```text
//! bosun notify add <name> --kind <kind> [--param key=value]... [--events <e>,<e>...]
//!                         [--min-gap <seconds>] --identity <name>   < secret
//! bosun notify list [--identity <name>]
//! bosun notify status --identity <name>
//! bosun notify telegram-health --identity <name>
//! bosun notify remove <name> --identity <name>
//! bosun notify test <name> --identity <name>
//! ```
//!
//! - `add` adds a channel to the identity: its kind, the kind's non-secret parameters, the
//!   events it gets (default all of `needs_you`, `repo_paused`, `ready_drained`,
//!   `resource_unhealthy`, `session_needs_you`, `session_done`). Select `repo_batch_result`
//!   explicitly with `--events`. The channel also has a minimum gap between two
//!   of its messages (default 60 s). The daemon keeps the secret in the OS credential store and
//!   the rest in the identity's database. A channel keeps the events it was added with: one
//!   added before an event existed does not get it, and is removed and added again to.
//! - `list` shows each live channel, its kind, parameters, events, gap, credential-store entry
//!   and whether the entry is present; never a secret. Without `--identity`, every identity of
//!   the configuration, each in a section of its own.
//! - `status` shows the live channels and their delivery counts for one identity. It reads
//!   credential presence and outbox metadata without sending anything.
//! - `telegram-health` shows the Telegram command worker's status for one identity.
//! - `remove` deletes the channel's credential-store entry and removes it.
//! - `test` sends a test message on the channel now and says whether it was accepted.
//!
//! `add`, `remove` and `test` change or send something: they need `--identity` (exit 2
//! without), and they send the daemon's operator token (`control::connect_operator`).
//!
//! # The secret
//!
//! `add` reads the secret from standard input, one line, its line end trimmed; there is no
//! argument or option for it, so it never shows in a process list or a shell's history. When
//! standard input is a terminal, `add` refuses (exit 2) and says to pipe it
//! (`Get-Clipboard | bosun notify add ...`, `pbpaste | bosun notify add ...`): the CLI cannot
//! turn the terminal's echo off without `unsafe` (#12), and an echoed token stays on the screen
//! and in the scrollback. A hidden prompt (echo off, through a small audited crate or
//! `bosun-proc`) is a follow-up.
//!
//! From a file: `bosun notify add ... < token.txt` in a POSIX shell or `cmd`; PowerShell has no
//! `<` redirection, so there it is `Get-Content token.txt | bosun notify add ...`.
//!
//! # JSON
//!
//! With `--format json` each command prints its method's result. The `list` command
//! without `--identity` prints an object keyed by identity.
//! A test message that was not accepted exits 1, after the result is printed.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal};

use bosun_api::{
    ChannelAddParams, ChannelParams, ChannelView, Channels, IdentityParams, NotifyStatus, method,
};
use clap::{Args, Subcommand};

use crate::control::connect_operator;
use crate::{Failure, Format, Global, Section, connect, exit, identities, output};

/// The events a channel gets when `--events` is not given.
fn default_events() -> impl Iterator<Item = String> {
    bosun_api::notify::EVENTS
        .iter()
        .copied()
        .filter(|event| *event != bosun_api::notify::REPO_BATCH_RESULT)
        .map(str::to_owned)
}

#[derive(Debug, Subcommand)]
pub(crate) enum NotifyCommand {
    /// Adds a channel; its secret is read from standard input (pipe it), never an argument.
    #[command(after_help = crate::EXIT_CODES)]
    Add(AddArgs),
    /// The identity's channels and whether each one's secret is present.
    #[command(after_help = crate::EXIT_CODES)]
    List,
    /// Shows delivery status for one identity. Requires --identity.
    #[command(after_help = crate::EXIT_CODES)]
    Status,
    /// Shows Telegram command worker health for one identity. Requires --identity.
    #[command(after_help = crate::EXIT_CODES)]
    TelegramHealth,
    /// Removes a channel and deletes its secret from the credential store.
    #[command(after_help = crate::EXIT_CODES)]
    Remove(NameArgs),
    /// Sends a test message on a channel now.
    #[command(after_help = crate::EXIT_CODES)]
    Test(NameArgs),
}

#[derive(Debug, Args)]
pub(crate) struct AddArgs {
    /// The channel's name within the identity: 1 to 32 of a-z, 0-9 and -.
    #[arg(value_name = "NAME")]
    name: String,
    /// The channel's kind.
    #[arg(long, value_name = "KIND")]
    kind: String,
    /// A non-secret parameter of the kind (a chat id, a URL); repeat for more.
    #[arg(long = "param", value_name = "KEY=VALUE", value_parser = parse_param)]
    params: Vec<(String, String)>,
    /// The events the channel gets, comma-separated.
    #[arg(long, value_name = "EVENTS", value_delimiter = ',', default_values_t = default_events())]
    events: Vec<String>,
    /// The least time between two of its messages, in seconds.
    #[arg(long = "min-gap", value_name = "SECONDS", default_value_t = 60)]
    min_gap: u64,
    /// Never given: the secret is read from standard input. Mutant
    /// `mutant_cli_notify_secret_argument` (#9) takes it as this option, where every process
    /// list and shell history shows it; without the mutant the option is hidden and refused.
    #[arg(long, value_name = "SECRET", hide = !SECRET_OPTION, value_parser = secret_option)]
    secret: Option<String>,
}

/// Whether `--secret` is taken: only under the mutant.
const SECRET_OPTION: bool = bosun_mutant::mutant!("mutant_cli_notify_secret_argument");

/// The value of `--secret`, refused unless [`SECRET_OPTION`].
fn secret_option(value: &str) -> Result<String, String> {
    if SECRET_OPTION {
        // Mutant (`mutant_cli_notify_secret_argument`): the secret is taken from the arguments.
        Ok(value.to_owned())
    } else {
        Err("the secret is read from standard input, never from the arguments".to_owned())
    }
}

#[derive(Debug, Args)]
pub(crate) struct NameArgs {
    /// The channel's name.
    #[arg(value_name = "NAME")]
    name: String,
}

fn parse_param(text: &str) -> Result<(String, String), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not KEY=VALUE"))?;
    if key.is_empty() {
        return Err(format!("{text:?} has no key"));
    }
    Ok((key.to_owned(), value.to_owned()))
}

/// The secret: one line of `input`, its line end trimmed. An empty line, or none, is refused.
pub(crate) fn read_secret(mut input: impl BufRead) -> Result<String, Failure> {
    let mut line = String::new();
    input
        .read_line(&mut line)
        .map_err(|e| Failure::new(exit::USAGE, format!("reading the secret: {e}")))?;
    let secret = line.strip_suffix('\n').unwrap_or(&line);
    let secret = secret.strip_suffix('\r').unwrap_or(secret);
    if secret.is_empty() {
        return Err(Failure::new(
            exit::USAGE,
            "no secret on standard input: pipe it, one line",
        ));
    }
    Ok(secret.to_owned())
}

/// The secret given as an argument: never, but under the mutant.
fn argument(args: &AddArgs) -> Option<String> {
    // `--secret` parses only under the mutant (`secret_option`), so this is `None` without it.
    args.secret.clone()
}

/// The identity a write names: `--identity`, required.
fn identity(global: &Global, command: &str) -> Result<String, Failure> {
    global.identity.clone().ok_or_else(|| {
        Failure::new(
            exit::USAGE,
            format!("notify {command} changes one identity's channels: pass --identity"),
        )
    })
}

fn json(value: &impl serde::Serialize) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}

/// Runs `notify <command>`.
pub(crate) async fn run(global: &Global, command: &NotifyCommand) -> Result<String, Failure> {
    match command {
        NotifyCommand::Add(args) => add(global, args).await,
        NotifyCommand::List => list(global).await,
        NotifyCommand::Status => status(global).await,
        NotifyCommand::TelegramHealth => telegram_health(global).await,
        NotifyCommand::Remove(args) => {
            let identity = identity(global, "remove")?;
            let (mut client, operator) = connect_operator(global).await?;
            let removed = client
                .call::<method::NotifyChannelRemove>(&ChannelParams {
                    operator,
                    identity,
                    name: args.name.clone(),
                })
                .await?;
            Ok(match global.format {
                Format::Json => json(&removed),
                _ => format!(
                    "{}: channel {} removed, and its secret deleted\n",
                    removed.identity, removed.name
                ),
            })
        }
        NotifyCommand::Test(args) => {
            let identity = identity(global, "test")?;
            let (mut client, operator) = connect_operator(global).await?;
            let tested = client
                .call::<method::NotifyChannelTest>(&ChannelParams {
                    operator,
                    identity,
                    name: args.name.clone(),
                })
                .await?;
            let text = match global.format {
                Format::Json => json(&tested),
                _ if tested.accepted => format!(
                    "{}: channel {} accepted the test message\n",
                    tested.identity, tested.name
                ),
                _ => String::new(),
            };
            if tested.accepted {
                Ok(text)
            } else {
                Err(Failure::new(
                    exit::FAILED,
                    format!(
                        "{}: channel {} did not accept the test message: {}",
                        tested.identity,
                        tested.name,
                        tested.error.as_deref().unwrap_or("no reason given")
                    ),
                )
                .with_stdout(text))
            }
        }
    }
}

async fn add(global: &Global, args: &AddArgs) -> Result<String, Failure> {
    let identity = identity(global, "add")?;
    let secret = if let Some(secret) = argument(args) {
        secret
    } else {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            return Err(Failure::new(
                exit::USAGE,
                "notify add reads the secret from standard input and will not echo it on a \
                 terminal: pipe it (`Get-Clipboard | bosun notify add ...`, \
                 `pbpaste | bosun notify add ...`)",
            ));
        }
        read_secret(stdin.lock())?
    };
    let (mut client, operator) = connect_operator(global).await?;
    let added = client
        .call::<method::NotifyChannelAdd>(&ChannelAddParams {
            operator,
            identity,
            name: args.name.clone(),
            kind: args.kind.clone(),
            params: args.params.iter().cloned().collect(),
            events: args.events.clone(),
            min_gap_s: args.min_gap,
            secret: Some(secret),
        })
        .await?;
    if global.format == Format::Json {
        return Ok(json(&added));
    }
    let mut out = format!("{}: channel added\n", added.identity);
    channel(&added.channel, &mut out);
    Ok(out)
}

async fn list(global: &Global) -> Result<String, Failure> {
    let names = identities(global, None)?;
    let mut client = connect(global).await?;
    let mut sections = Vec::new();
    for name in names {
        let channels = client
            .call::<method::NotifyChannelList>(&IdentityParams { identity: name })
            .await?;
        sections.push(Section::of(&channels.identity.clone(), &channels, render)?);
    }
    Ok(output(global, sections))
}

async fn status(global: &Global) -> Result<String, Failure> {
    let identity = global
        .identity
        .clone()
        .ok_or_else(|| Failure::new(exit::USAGE, "notify status requires --identity"))?;
    let result = connect(global)
        .await?
        .call::<method::NotifyChannelStatus>(&IdentityParams { identity })
        .await?;
    Ok(match global.format {
        Format::Json => json(&result),
        _ => render_status(&result),
    })
}

async fn telegram_health(global: &Global) -> Result<String, Failure> {
    let identity = global
        .identity
        .clone()
        .ok_or_else(|| Failure::new(exit::USAGE, "notify telegram-health requires --identity"))?;
    let health = connect(global)
        .await?
        .call::<method::NotifyTelegramHealth>(&IdentityParams { identity })
        .await?;
    if matches!(global.format, Format::Json) {
        return Ok(json(&health));
    }
    let timestamp = |ms: Option<i64>| ms.map_or_else(|| "none".to_owned(), crate::time::format);
    let error = health
        .last_error
        .map_or_else(|| "none".to_owned(), |error| format!("{error:?}"));
    Ok(format!(
        "Telegram worker {:?}\nSince daemon startup {}\nLast successful poll {}\n\
         Last successful reply {}\nReply attempts {} successful, {} failed\nRate limits {}\n\
         Last error {}\n",
        health.state,
        crate::time::format(health.daemon_started_ms),
        timestamp(health.last_poll_ok_ms),
        timestamp(health.last_reply_ok_ms),
        health.reply_successes,
        health.reply_failures,
        health.rate_limits,
        error,
    ))
}

fn render_status(status: &NotifyStatus) -> String {
    let mut out = crate::render::header(&status.identity);
    if status.channels.is_empty() {
        out.push_str("no channels configured\n");
    }
    for channel in &status.channels {
        let secret = if channel.secret_present {
            "present"
        } else {
            "missing"
        };
        let age = channel
            .oldest_pending_age_ms
            .map(|ms| crate::time::span(ms.unsigned_abs()));
        let retry = channel.next_retry_at_ms.map(crate::time::format);
        let _ = writeln!(
            out,
            "{} ({}) | secret {secret} | pending {}, sent {}, dropped {} | \
             oldest pending {} | next retry {} | last failure {}",
            channel.name,
            channel.kind,
            channel.pending,
            channel.sent,
            channel.dropped,
            age.as_deref().unwrap_or("none"),
            retry.as_deref().unwrap_or("none"),
            channel.last_failure.as_deref().unwrap_or("none"),
        );
    }
    out
}

/// One identity's channels as text.
fn render(channels: &Channels, out: &mut String) {
    out.push_str(&crate::render::header(&channels.identity));
    if channels.channels.is_empty() {
        out.push_str("no channels\n");
    }
    for view in &channels.channels {
        channel(view, out);
    }
}

fn channel(view: &ChannelView, out: &mut String) {
    let params = view
        .params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    let _ = writeln!(
        out,
        "{} ({}): events {}; min gap {} s; secret {} ({}){}{}",
        view.name,
        view.kind,
        view.events.join(","),
        view.min_gap_s,
        if view.secret_present {
            "present"
        } else {
            "MISSING"
        },
        view.secret_entry,
        if params.is_empty() { "" } else { "; " },
        params,
    );
}

#[cfg(test)]
mod tests {
    use bosun_client::framing;
    use clap::Parser;
    use serde_json::{Value, json};
    use tokio::io::{AsyncRead, AsyncWrite, BufReader};

    use super::*;
    use crate::{Cli, Command};

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("bosun").chain(args.iter().copied()))
    }

    async fn serve_status(stream: impl AsyncRead + AsyncWrite + Unpin, result: &Value) {
        let (read, mut write) = tokio::io::split(stream);
        let mut read = BufReader::new(read);
        let hello = json!({
            "api_version": bosun_api::API_VERSION, "daemon_version": "test", "pid": 1,
        });
        for (method, result) in [("hello", &hello), ("notify.channel.status", result)] {
            let line = framing::read_line(&mut read).await.unwrap().unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            if method == "notify.channel.status" {
                assert_eq!(request["params"], json!({"identity": "work"}));
            }
            framing::write_message(
                &mut write,
                &json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            )
            .await
            .unwrap();
        }
        assert!(framing::read_line(&mut read).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn notify_status_reads_one_identity_and_formats_the_summary() {
        let missing = parse(&["notify", "status"]).unwrap();
        assert_eq!(
            run(&missing.global, &NotifyCommand::Status)
                .await
                .unwrap_err()
                .code,
            exit::USAGE
        );

        let dir = tempfile::tempdir().unwrap();
        let endpoint = if cfg!(windows) {
            format!(
                "bosun-cli-notify-status-{}-{}",
                std::process::id(),
                dir.path().file_name().unwrap().to_string_lossy()
            )
        } else {
            dir.path().join("status.sock").display().to_string()
        };
        let result = json!({
            "identity": "work",
            "channels": [{
                "name": "ops", "kind": "telegram", "secret_present": false,
                "pending": 1, "sent": 2, "dropped": 3,
                "oldest_pending_age_ms": 60_000, "next_retry_at_ms": 1_000,
                "last_failure": "rate_limited"
            }]
        });
        for format in ["text", "json"] {
            let cli = parse(&[
                "notify",
                "status",
                "--identity",
                "work",
                "--endpoint",
                &endpoint,
                "--format",
                format,
            ])
            .unwrap();
            let Command::Notify(command @ NotifyCommand::Status) = &cli.command else {
                panic!("{cli:?}");
            };
            #[cfg(windows)]
            let pipe = tokio::net::windows::named_pipe::ServerOptions::new()
                .create(bosun_client::Endpoint::new(&endpoint).path())
                .unwrap();
            #[cfg(unix)]
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            let server = async {
                #[cfg(windows)]
                {
                    pipe.connect().await.unwrap();
                    serve_status(pipe, &result).await;
                }
                #[cfg(unix)]
                {
                    let (stream, _) = listener.accept().await.unwrap();
                    serve_status(stream, &result).await;
                    std::fs::remove_file(&endpoint).unwrap();
                }
            };
            let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(run(&cli.global, command), server)
            })
            .await
            .unwrap();
            let output = output.unwrap();
            if format == "json" {
                assert_eq!(serde_json::from_str::<Value>(&output).unwrap(), result);
            } else {
                assert!(output.contains(
                    "ops (telegram) | secret missing | pending 1, sent 2, dropped 3 | \
                     oldest pending 0:01:00 | next retry 1970-01-01T00:00:01Z | last failure rate_limited"
                ));
            }
        }
    }

    /// #9: the secret has no argument or option (`mutant_cli_notify_secret_argument` adds
    /// `--secret`); the reader takes one line from standard input, its line end trimmed, and
    /// refuses an empty one.
    #[test]
    fn the_secret_is_read_from_stdin_never_from_the_arguments() {
        assert!(parse(&["notify", "add", "ops", "--kind", "fake", "--secret", "x"]).is_err());
        assert!(parse(&["notify", "add", "ops", "x", "--kind", "fake"]).is_err());
        assert!(parse(&["notify", "add", "ops", "--kind", "fake", "x"]).is_err());
        let cli = parse(&[
            "notify",
            "add",
            "ops",
            "--kind",
            "fake",
            "--param",
            "sink=s",
            "--events",
            "needs_you,repo_paused",
        ])
        .unwrap();
        let Command::Notify(NotifyCommand::Add(args)) = &cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(args.params, [("sink".to_owned(), "s".to_owned())]);
        assert_eq!(args.events, ["needs_you", "repo_paused"]);
        assert_eq!(args.min_gap, 60);
        assert_eq!(read_secret(&b"tok-123\r\n"[..]).unwrap(), "tok-123");
        assert_eq!(read_secret(&b"tok-123\nsecond"[..]).unwrap(), "tok-123");
        assert_eq!(read_secret(&b"tok-123"[..]).unwrap(), "tok-123");
        assert_eq!(read_secret(&b"\r\n"[..]).unwrap_err().code, exit::USAGE);
        assert_eq!(read_secret(&b""[..]).unwrap_err().code, exit::USAGE);
    }

    #[test]
    fn batch_results_require_an_explicit_event_selection() {
        let add = ["notify", "add", "ops", "--kind", "fake"];
        let cli = parse(&add).unwrap();
        let Command::Notify(NotifyCommand::Add(defaults)) = cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(
            defaults.events,
            [
                "needs_you",
                "repo_paused",
                "ready_drained",
                "resource_unhealthy",
                "session_needs_you",
                "session_done",
            ]
        );

        let cli = parse(&[&add[..], &["--events", "repo_batch_result"]].concat()).unwrap();
        let Command::Notify(NotifyCommand::Add(explicit)) = cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(explicit.events, ["repo_batch_result"]);
    }
}
