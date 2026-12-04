//! `bosund`, the bosun daemon (#6, #24).
//!
//! Loads the configuration, claims the local endpoint, opens one store and starts one ingest
//! per identity, reads the commits of each identity's repositories (at start, on a timer and
//! on every reingest), publishes each identity's events to its subscribers (#69), and answers
//! the local API until Ctrl-C, SIGTERM (Unix) or a console
//! close, logoff or shutdown event (Windows). Then it stops listening (a Unix socket file is
//! removed), stops every ingest after its pass in progress, and closes every store, which
//! checkpoints and truncates its WAL.
//!
//! ```text
//! bosund [--config <file>] [--endpoint <socket or pipe>] [--operator-file <file>]
//!        [--log-file <file>]
//! ```
//!
//! At start it writes a fresh operator token, the credential of the control switches (#67), to
//! `--operator-file`, else the file `bosun_client::operator::path` names (`BOSUN_OPERATOR_FILE`,
//! else per endpoint); a file inside a configured repository's checkout is refused (exit code
//! 1). A clean stop removes the file, unless another daemon has since written its own token
//! there.
//!
//! Every log line goes to stderr and to the log file (#137): `--log-file`, else the file
//! `bosun_client::log::path` names (`BOSUN_LOG_FILE`, else per endpoint beside the
//! configuration), rotated by size. A file that cannot be opened leaves stderr only.
//!
//! The configuration is `--config`, else `bosun_config::default_path` (`BOSUN_CONFIG`, else
//! the platform's location). The endpoint is `--endpoint`, else `bosun_client::Endpoint::resolve`
//! (`BOSUN_ENDPOINT`, else per user).
//!
//! # Exit codes
//!
//! | Code | Meaning |
//! | --- | --- |
//! | 0 | stopped by a signal, cleanly |
//! | 1 | failed: the endpoint could not be bound, or a store or ingest could not start |
//! | 2 | bad arguments |
//! | 3 | the configuration is unreadable or invalid, or the configured HTTP listener could not start |
//! | 4 | another instance already listens at the endpoint; it keeps running |
//!
//! With code 4 the message on stderr is
//! `bosund: another instance is already running at <endpoint> (pid <pid>)`, the pid omitted
//! when the other instance did not answer `hello` in time.
#![cfg_attr(
    test,
    allow(clippy::disallowed_methods, reason = "a test's own children")
)]

mod adb;
mod agent;
mod api;
mod blockers;
mod board;
mod cards;
#[cfg(test)]
mod cards_tests;
mod child;
mod commits;
mod config_watch;
#[cfg(all(test, windows))]
mod console_tests;
mod control;
mod delivery;
mod devices;
mod doctor;
mod events;
mod executor;
mod health;
mod heat;
mod heat_card;
#[cfg(test)]
mod heat_tests;
mod item;
mod leases;
mod listen;
mod log;
mod loops;
mod notify;
#[cfg(test)]
mod notify_hook_tests;
mod notify_outbox;
#[cfg(test)]
mod notify_outbox_tests;
#[cfg(test)]
mod notify_tests;
mod overview;
mod pace;
mod private_file;
mod quarantine;
mod repo_set;
mod slots;
mod state;
#[cfg(test)]
mod stream_tests;
#[cfg(any(test, feature = "synthetic-smoke"))]
mod synthetic_smoke;
mod telegram_bot;
mod thermal;
#[cfg(test)]
mod view_tests;
#[cfg(feature = "web")]
mod web;

use std::path::PathBuf;
use std::process::ExitCode;

use bosun_client::Endpoint;
use bosun_config::SystemProbe;

use crate::state::Failure;

/// Exit codes; see the crate documentation.
mod exit {
    pub(crate) const FAILED: u8 = 1;
    pub(crate) const USAGE: u8 = 2;
    pub(crate) const CONFIG: u8 = 3;
    pub(crate) const RUNNING: u8 = 4;
}

const USAGE: &str = "\
usage: bosund [--config <file>] [--endpoint <socket or pipe>] [--operator-file <file>]
              [--log-file <file>]

The bosun daemon: ingests each identity's transcripts and serves the local API.

exit codes: 0 stopped cleanly, 1 failed, 2 bad arguments, 3 bad configuration,
            4 another instance is already running";

#[derive(Debug, Default)]
struct Args {
    config: Option<PathBuf>,
    endpoint: Option<String>,
    operator_file: Option<PathBuf>,
    log_file: Option<PathBuf>,
    #[cfg(feature = "synthetic-smoke")]
    synthetic_bot_port: Option<std::num::NonZeroU16>,
}

fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut parsed = Args::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                parsed.config = Some(args.next().ok_or("--config needs a file")?.into());
            }
            "--endpoint" => {
                parsed.endpoint = Some(args.next().ok_or("--endpoint needs a name")?.clone());
            }
            "--operator-file" => {
                parsed.operator_file =
                    Some(args.next().ok_or("--operator-file needs a file")?.into());
            }
            "--log-file" => {
                parsed.log_file = Some(args.next().ok_or("--log-file needs a file")?.into());
            }
            #[cfg(feature = "synthetic-smoke")]
            "--synthetic-bot-port" => {
                parsed.synthetic_bot_port = Some(
                    args.next()
                        .and_then(|port| port.parse().ok())
                        .ok_or("--synthetic-bot-port needs a nonzero port")?,
                );
            }
            "-h" | "--help" => return Ok(None),
            "-V" | "--version" => {
                println!("bosund {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Some(parsed))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            if !args.iter().any(|a| a == "-V" || a == "--version") {
                println!("{USAGE}");
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            crate::log::log!("bosund: {e}\n{USAGE}");
            return ExitCode::from(exit::USAGE);
        }
    };

    #[cfg(feature = "synthetic-smoke")]
    if let Some(port) = args.synthetic_bot_port {
        synthetic_smoke::enable(port);
    }

    let Some(config_path) = args.config.or_else(bosun_config::default_path) else {
        crate::log::log!("bosund: no configuration file: pass --config or set BOSUN_CONFIG");
        return ExitCode::from(exit::CONFIG);
    };
    let endpoint = match args
        .endpoint
        .map(Endpoint::new)
        .map_or_else(Endpoint::resolve, Ok)
    {
        Ok(endpoint) => endpoint,
        Err(e) => {
            crate::log::log!("bosund: {e}");
            return ExitCode::from(exit::FAILED);
        }
    };
    // The log file first, so a configuration that fails to load is in it too.
    let log_file = args
        .log_file
        .unwrap_or_else(|| bosun_client::log::path(&config_path, &endpoint));
    match log::init(&log_file) {
        Ok(()) => log::log!("bosund: logging to {}", log_file.display()),
        Err(e) => log::log!("bosund: no log file ({e}); logging to stderr only"),
    }

    let config = match bosun_config::load(&config_path, &SystemProbe::new()) {
        Ok(config) => config,
        Err(e) => {
            crate::log::log!("bosund: {}: {e}", config_path.display());
            return ExitCode::from(exit::CONFIG);
        }
    };
    for notice in &config.notices {
        crate::log::log!("bosund: {}: {notice}", config_path.display());
    }

    let operator_file = match args
        .operator_file
        .map_or_else(|| bosun_client::operator::path(&endpoint), Ok)
    {
        Ok(file) => file,
        Err(e) => {
            crate::log::log!("bosund: {e}");
            return ExitCode::from(exit::FAILED);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            crate::log::log!("bosund: cannot start the runtime: {e}");
            return ExitCode::from(exit::FAILED);
        }
    };
    match runtime.block_on(state::run(
        config,
        config_path,
        endpoint,
        operator_file,
        stop_signal(),
    )) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Running { endpoint, pid }) => {
            let pid = pid.map_or_default(|pid| format!(" (pid {pid})"));
            crate::log::log!("bosund: another instance is already running at {endpoint}{pid}");
            ExitCode::from(exit::RUNNING)
        }
        Err(Failure::Config(e)) => {
            crate::log::log!("bosund: {e}");
            ExitCode::from(exit::CONFIG)
        }
        Err(Failure::Other(e)) => {
            crate::log::log!("bosund: {e}");
            ExitCode::from(exit::FAILED)
        }
    }
}

/// Completes on the first stop request. A signal that cannot be registered is never
/// delivered; it does not stop the daemon.
async fn stop_signal() {
    async fn or_pending<T, E>(registered: Result<T, E>, wait: impl AsyncFnOnce(T)) {
        match registered {
            Ok(signal) => wait(signal).await,
            Err(_) => std::future::pending().await,
        }
    }
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let term = or_pending(signal(SignalKind::terminate()), async |mut s| {
            s.recv().await;
        });
        tokio::select! {
            () = ctrl_c => {}
            () = term => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let close = or_pending(windows::ctrl_close(), async |mut s| {
            s.recv().await;
        });
        let logoff = or_pending(windows::ctrl_logoff(), async |mut s| {
            s.recv().await;
        });
        let shutdown = or_pending(windows::ctrl_shutdown(), async |mut s| {
            s.recv().await;
        });
        let brk = or_pending(windows::ctrl_break(), async |mut s| {
            s.recv().await;
        });
        tokio::select! {
            () = ctrl_c => {}
            () = close => {}
            () = logoff => {}
            () = shutdown => {}
            () = brk => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn arguments_are_parsed() {
        let parsed = parse(&args(&[
            "--config",
            "c.toml",
            "--endpoint",
            "e",
            "--operator-file",
            "o.token",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.config, Some(PathBuf::from("c.toml")));
        assert_eq!(parsed.endpoint.as_deref(), Some("e"));
        assert_eq!(parsed.operator_file, Some(PathBuf::from("o.token")));
        assert!(parse(&args(&["--operator-file"])).is_err());
        assert!(parse(&args(&["--config"])).is_err());
        assert!(parse(&args(&["--bogus"])).is_err());
        assert!(parse(&args(&["--help"])).unwrap().is_none());
    }
}
