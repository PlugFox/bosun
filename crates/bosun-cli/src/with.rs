//! `bosun with [--repo <name>] [--wait <dur>] [--timeout <dur>] <resource>... -- <command>
//! [args...]` (#8, "Leases"; E16; #207): runs a command under the daemon's leases of the named
//! resources, the leases items take, so interactive work and scripts need no lock files of
//! their own.
//!
//! - It connects, reads the operator token (as `pause` does, `control.rs`) and asks
//!   `lease.acquire` for its own pid; it polls every [`POLL`] until the whole set is granted,
//!   saying on stderr when it starts waiting and how long it waited.
//! - `--wait <dur>` (`<digits><s|m|h|d>`, `time.rs`) bounds that wait, measured from the first
//!   `lease.acquire`; `0s` asks once and does not wait. When the set is not granted by then
//!   (also in the middle of a reconnect), the request is withdrawn as after Ctrl-C (below),
//!   the command is not run and the exit code is 75 ([`exit::NOT_GRANTED`], sysexits'
//!   `EX_TEMPFAIL`, "try again later"). Without it the wait is unbounded.
//! - `--timeout <dur>` (more than zero) bounds the command, measured from its start. Past it,
//!   `bosun` kills the command's process tree, waits for it to end, releases the lease and
//!   exits 124 ([`exit::TIMED_OUT`], GNU `timeout`'s code). On Windows the kill is
//!   `%SystemRoot%\System32\taskkill.exe /T /F /PID <pid>`: `/T` follows parent pids, so a
//!   descendant whose parent already ended is not reached (a Job object would reach it, but
//!   that is `unsafe` FFI, not in a client crate). On Unix it is `SIGKILL` to the command's pid
//!   through `kill`, and its descendants are not reached. A kill that fails is said on stderr
//!   and `bosun` keeps waiting for the command: it never runs on without the lease.
//! - Inside a verdict: 75 is the conventional "not ready" code (sysexits' `EX_TEMPFAIL`) that a
//!   repository can declare as its verdict's not-ready exit (`repo.<name>.verdict.unready_exit`,
//!   #204), so a verdict whose `bosun with --wait` runs out is then retried uncounted instead of
//!   failing; 124 (`--timeout`) is a failure like any other non-zero exit.
//! - Then it runs the command with inherited standard input, output and error, waits for it,
//!   releases the lease (`lease.release`) and exits with the command's exit code; a command
//!   killed by a signal is 128 + the signal, as a shell reports it.
//! - A daemon that cannot be reached, or that refuses, is an error of its usual exit code, and
//!   the command is not run. A request for a quarantined resource instance (#206: a probed
//!   device that did not answer within its grace after a run) is such a refusal: exit 1, the
//!   daemon's message on stderr (the instance, since when, why, and `bosun lease clear
//!   <instance>`), also when the instance is quarantined while the request waits. Ctrl-C while waiting withdraws the request and exits 130: one
//!   `lease.release` on a connection of its own (the one in use may hold the unread reply of
//!   the call the Ctrl-C cut short), for at most [`WITHDRAW_TIMEOUT`] and without reconnecting;
//!   it says "withdrawn" only when the daemon answered, and a second Ctrl-C stops it. While the
//!   command runs Ctrl-C is the command's to handle (a terminal sends it to the command too).
//! - A daemon restart while waiting or while the command runs is survived: a call that loses
//!   its connection, or whose operator token the daemon no longer knows (a restart came
//!   between), connects again, re-reads the operator token and is sent again (the restarted
//!   daemon reloads a granted lease from its journal and files a wait anew). From the first
//!   failure on, every reconnect and every call sent again is [`POLL`] apart, for at most
//!   [`RECONNECT_PATIENCE`] in all, also when the reconnects succeed and the call keeps failing
//!   (a daemon that answers `hello` but drops the lease call); then a wait ends with exit code 4
//!   and the command is not run, and a release after the command is reported on stderr while
//!   the command's exit code stands. "The daemon restarted" is said only when the operator
//!   token changed.
//! - On Unix, while the command runs, a SIGTERM or SIGHUP to `bosun` (`timeout`, a
//!   supervisor's `kill`, a hang-up) is passed on to the command, by its pid only, through the
//!   POSIX `kill` utility (the client crates have no `unsafe`); `bosun` keeps waiting for it,
//!   releases the lease and exits with its code (128 + the signal if the signal killed it). So
//!   the command never runs on without the lease.
//! - On Windows a bare program name (no path separator, no extension) is looked up as the shell
//!   does: each `PATH` directory in order, with each extension of `PATHEXT` (default
//!   `.COM;.EXE;.BAT;.CMD`), so `npm`, `yarn` or `gradlew` find their `.cmd` or `.bat`. The
//!   standard library runs a `.bat`/`.cmd` through `cmd.exe` with its own argument escaping and
//!   refuses an argument it cannot escape safely; that refusal is "cannot run".
//! - On Windows a program `bash` or `sh` (bare, in any case, with or without `.exe`) is Git for
//!   Windows' `bin\bash.exe` / `bin\sh.exe` (else `usr\bin\...`) of the installation `git.exe`
//!   on `PATH` belongs to, found as the verdict shell's `sh` is (`bosun_config::tools::git_shell`):
//!   the first `bash.exe` on `PATH` is often `System32\bash.exe`, the WSL launcher, which may
//!   hang. Found nowhere, it is looked up as any program; a path (`.\bash`) is spawned as given.
//! - Windows limitation: `taskkill /F` of `bosun.exe` alone leaves the command running without
//!   the lease. Ending it with `bosun` needs a Job object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`),
//!   that is `unsafe` FFI, which a client crate does not have. Closing the console ends both.
//! - If `bosun` itself is killed outright, the daemon releases the lease when it next looks:
//!   the holder is this process.
//! - The identity is `--identity`, else the owner of `--repo`, else the configuration's only
//!   identity; with several, `--identity` is required.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use bosun_api::rpc::code;
use bosun_api::{AcquireParams, Method, ReleaseParams, method};
use bosun_client::{Client, Error};
use clap::Args;

use crate::time::Span;
use crate::{Failure, Global, exit, identities};

/// How often a waiting request is asked about, and how often a lost daemon is reconnected to.
const POLL: Duration = Duration::from_millis(500);

/// How long failed reconnects to a daemon that went away are tried before `with` gives up.
const RECONNECT_PATIENCE: Duration = Duration::from_secs(60);

/// How long the withdrawal after Ctrl-C (connect and `lease.release`) may take.
const WITHDRAW_TIMEOUT: Duration = Duration::from_secs(3);

/// The exit code of an interrupt while waiting, as a shell reports SIGINT.
const INTERRUPTED: i32 = 130;

#[derive(Debug, Args)]
pub(crate) struct WithArgs {
    /// The repository whose instances of repository-scope resources are leased (its name in
    /// the configuration); it also picks the identity when --identity is absent.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    /// The resources to lease, by their names in the configuration (`[resource.<name>]`).
    #[arg(value_name = "RESOURCE", required = true, num_args = 1..)]
    resources: Vec<String>,
    /// Gives up when the leases are not granted within this long (30s, 10m, 2h, 1d; 0s: do
    /// not wait): the request is withdrawn, the command is not run, and the exit code is 75.
    #[arg(long, value_name = "DUR", value_parser = crate::time::parse_wait)]
    wait: Option<Span>,
    /// Kills the command's process tree when it runs longer than this (more than zero); the
    /// leases are released and the exit code is 124.
    #[arg(long, value_name = "DUR", value_parser = crate::time::parse_timeout)]
    timeout: Option<Span>,
    /// The command and its arguments, after `--`.
    #[arg(value_name = "COMMAND", required = true, last = true, num_args = 1..)]
    command: Vec<String>,
}

/// The one identity the lease is asked of.
fn identity(global: &Global, args: &WithArgs) -> Result<String, Failure> {
    one_identity(global, args.repo.as_deref(), "pass --identity or --repo")
}

/// The one identity a command acts as: `--identity`, else the owner of `repo`, else the
/// configuration's only identity; with several, a usage error that ends with `hint` (`bosun
/// lease clear` shares it).
pub(crate) fn one_identity(
    global: &Global,
    repo: Option<&str>,
    hint: &str,
) -> Result<String, Failure> {
    let mut names = identities(global, repo)?;
    match names.len() {
        1 => Ok(names.remove(0)),
        0 => Err(Failure::new(
            exit::CONFIG,
            "the configuration names no identity",
        )),
        _ => Err(Failure::new(
            exit::USAGE,
            format!("the configuration names several identities: {hint}"),
        )),
    }
}

/// `with`: the command's exit code, or why it was not run.
pub(crate) async fn with(global: &Global, args: &WithArgs) -> Result<i32, Failure> {
    let identity = identity(global, args)?;
    with_daemon(
        args,
        identity,
        || crate::control::connect_operator(global),
        RECONNECT_PATIENCE,
        Interrupts::new,
    )
    .await
}

/// [`with`] against the daemon `connect` reaches (it yields a client and the operator token,
/// read anew at each connect), with `patience` for a lost daemon and Ctrl-C from what
/// `interrupts` makes (once connected, so Ctrl-C before that still ends `bosun` at once).
async fn with_daemon<C, F, I: Interrupt>(
    args: &WithArgs,
    identity: String,
    mut connect: C,
    patience: Duration,
    interrupts: impl FnOnce() -> Result<I, Failure>,
) -> Result<i32, Failure>
where
    C: FnMut() -> F,
    F: Future<Output = Result<(Client, String), Failure>>,
{
    let (client, operator) = connect().await?;
    let names = args.resources.join(", ");
    let mut daemon = Daemon {
        client,
        operator,
        connect,
        patience,
        names: names.clone(),
        restarts: 0,
    };
    let pid = std::process::id();
    let ask = |operator: &str| AcquireParams {
        operator: operator.to_owned(),
        identity: identity.clone(),
        repo: args.repo.clone(),
        resources: args.resources.clone(),
        pid,
    };
    let release = |operator: &str| ReleaseParams {
        operator: operator.to_owned(),
        pid,
    };
    let mut interrupts = interrupts()?;
    let started = Instant::now();
    let deadline = if bosun_mutant::mutant!("mutant_cli_with_wait_unbounded") {
        // Mutant (`mutant_cli_with_wait_unbounded`): `--wait` is ignored and the wait goes on.
        None
    } else {
        args.wait
            .as_ref()
            .map(|wait| tokio::time::Instant::now() + wait.duration)
    };
    let first = match daemon.call::<method::LeaseAcquire>(&ask).await {
        Ok(answer) => answer,
        Err(refused) => {
            if bosun_mutant::mutant!("mutant_cli_with_runs_on_refusal") {
                // Mutant (`mutant_cli_with_runs_on_refusal`): the command runs although the
                // daemon refused the lease.
                let _ = run_command(&args.command);
            }
            return Err(refused);
        }
    };
    if !first.granted {
        eprintln!("bosun: waiting for {names}");
        loop {
            let polled = tokio::select! {
                polled = async {
                    tokio::time::sleep(POLL).await;
                    if bosun_mutant::mutant!("mutant_cli_with_wait_not_reconnected") {
                        // Mutant (`mutant_cli_with_wait_not_reconnected`): a poll is asked on
                        // the connection it has, so a daemon restart ends the wait with an
                        // error.
                        daemon
                            .client
                            .call::<method::LeaseAcquire>(&ask(&daemon.operator))
                            .await
                            .map_err(Failure::from)
                    } else {
                        daemon.call::<method::LeaseAcquire>(&ask).await
                    }
                } => Ok(polled),
                () = interrupts.recv() => Err(Stopped::Interrupted),
                () = until(deadline) => Err(Stopped::OutOfTime),
            };
            let polled = match polled {
                Ok(polled) => polled,
                Err(stopped) => {
                    let withdrawn = daemon.interrupted(&release, &mut interrupts).await;
                    let (note, code) = stopped.note(&names, args.wait.as_ref(), &withdrawn);
                    eprintln!("bosun: {note}");
                    return Ok(code);
                }
            };
            match polled {
                Ok(answer) if answer.granted => break,
                Ok(_) => {}
                Err(lost) => {
                    if bosun_mutant::mutant!("mutant_cli_with_runs_after_daemon_lost")
                        && lost.code == exit::NOT_RUNNING
                    {
                        // Mutant (`mutant_cli_with_runs_after_daemon_lost`): the command runs
                        // although the daemon never came back to grant the lease.
                        let _ = run_command(&args.command);
                    }
                    return Err(lost);
                }
            }
        }
        eprintln!(
            "bosun: {names} granted after {:.1} s",
            started.elapsed().as_secs_f64()
        );
    }
    let ran = run_under_lease(&args.command, args.timeout.as_ref()).await;
    daemon.release(&release).await;
    ran
}

/// The connection `with` talks over, and how to make it again when the daemon restarts.
struct Daemon<C> {
    client: Client,
    /// The operator token of the daemon `client` reaches.
    operator: String,
    connect: C,
    patience: Duration,
    /// The resources, for the messages.
    names: String,
    /// How many times a restart (a new operator token) was said.
    restarts: u32,
}

/// Why a wait ended before the grant.
enum Stopped {
    /// Ctrl-C.
    Interrupted,
    /// `--wait` ran out.
    OutOfTime,
}

impl Stopped {
    /// What `bosun` says and the exit code, given `--wait` and how the withdrawal went.
    fn note(
        &self,
        names: &str,
        wait: Option<&Span>,
        withdrawn: &Result<(), String>,
    ) -> (String, i32) {
        match self {
            Self::Interrupted => (withdrawal_note(names, withdrawn), INTERRUPTED),
            Self::OutOfTime => (
                format!(
                    "{names} not granted within {}; the request {}",
                    wait.map_or("", |w| w.text.as_str()),
                    withdrawn_tail(withdrawn)
                ),
                i32::from(exit::NOT_GRANTED),
            ),
        }
    }
}

/// Done at `deadline`; never without one.
async fn until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// What `bosun` says after Ctrl-C while waiting, given how the withdrawal went.
fn withdrawal_note(names: &str, withdrawn: &Result<(), String>) -> String {
    format!(
        "interrupted; the request for {names} {}",
        withdrawn_tail(withdrawn)
    )
}

/// How a withdrawal went, as the end of a sentence about the request.
fn withdrawn_tail(withdrawn: &Result<(), String>) -> String {
    match withdrawn {
        Ok(()) => "is withdrawn".to_owned(),
        Err(e) => {
            format!("may not be withdrawn ({e}); the daemon drops it as this process ends")
        }
    }
}

impl<C, F> Daemon<C>
where
    C: FnMut() -> F,
    F: Future<Output = Result<(Client, String), Failure>>,
{
    /// Calls `M` with the params `params` builds from the operator token. A lost connection, or
    /// a token the daemon no longer knows (a restart came between), reconnects and sends the
    /// call again, with the new token.
    async fn call<M: Method>(
        &mut self,
        params: impl Fn(&str) -> M::Params,
    ) -> Result<M::Result, Failure> {
        let mut lost_since: Option<Instant> = None;
        loop {
            let error = match self.client.call::<M>(&params(&self.operator)).await {
                Ok(result) => return Ok(result),
                Err(e) => e,
            };
            let stale = matches!(&error, Error::Rpc(rpc) if rpc.code == code::UNAUTHORIZED);
            let lost = matches!(error, Error::Io(_) | Error::Closed | Error::Timeout);
            if !stale && !lost {
                return Err(Failure::from(error));
            }
            // Mutant (`mutant_cli_with_retry_unbounded`): a call that fails again after a
            // reconnect that succeeded is sent again at once and for ever.
            if let Some(since) = lost_since
                && !bosun_mutant::mutant!("mutant_cli_with_retry_unbounded")
            {
                // A reconnect succeeded and the call failed again: the patience bounds that
                // too, and the next try waits its turn.
                if since.elapsed() >= self.patience {
                    return Err(self.gave_up(&error.to_string()));
                }
                tokio::time::sleep(POLL).await;
            }
            let since = *lost_since.get_or_insert_with(Instant::now);
            let before = std::mem::take(&mut self.operator);
            self.reconnect(since).await?;
            if self.operator != before {
                self.restarts += 1;
                eprintln!(
                    "bosun: the daemon restarted; asking it again for {}",
                    self.names
                );
            } else if stale {
                // The daemon did not restart: the token is simply refused.
                return Err(Failure::from(error));
            }
        }
    }

    /// Releases the lease after the command (reconnecting as [`Daemon::call`] does); a release
    /// that fails is said on stderr, and the command's exit code stands.
    async fn release(&mut self, release: impl Fn(&str) -> ReleaseParams) {
        let released = if bosun_mutant::mutant!("mutant_cli_with_release_not_reconnected") {
            // Mutant (`mutant_cli_with_release_not_reconnected`): the release is sent once on
            // the connection it has, so a restarted daemon never hears it.
            self.client
                .call::<method::LeaseRelease>(&release(&self.operator))
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        } else {
            self.call::<method::LeaseRelease>(&release)
                .await
                .map(|_| ())
                .map_err(|e| e.message)
        };
        if let Err(e) = released {
            eprintln!(
                "bosun: the lease of {} is not released ({e}); the daemon releases it as this \
                 process ends",
                self.names
            );
        }
    }

    /// Withdraws a waiting request after Ctrl-C ([`Daemon::withdraw`]); a second Ctrl-C from
    /// `interrupts` stops it.
    async fn interrupted(
        &mut self,
        release: impl Fn(&str) -> ReleaseParams,
        interrupts: &mut impl Interrupt,
    ) -> Result<(), String> {
        if bosun_mutant::mutant!("mutant_cli_with_withdraw_reconnects") {
            // Mutant (`mutant_cli_with_withdraw_reconnects`): the withdrawal goes over the
            // connection the Ctrl-C cut a call short on, reconnecting for as long as a lost
            // daemon is waited for.
            return self
                .call::<method::LeaseRelease>(&release)
                .await
                .map(drop)
                .map_err(|e| e.message);
        }
        tokio::select! {
            withdrawn = self.withdraw(&release) => withdrawn,
            () = interrupts.recv() => Err("interrupted again".to_owned()),
        }
    }

    /// Withdraws a waiting request after Ctrl-C: one `lease.release` on a connection of its
    /// own (the current one may hold the reply of the call the Ctrl-C cut short, which the
    /// release would read as its own), within [`WITHDRAW_TIMEOUT`], with no reconnects.
    async fn withdraw(&mut self, release: impl Fn(&str) -> ReleaseParams) -> Result<(), String> {
        let once = async {
            let (mut client, operator) = (self.connect)().await.map_err(|e| e.message)?;
            client
                .call::<method::LeaseRelease>(&release(&operator))
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        };
        tokio::time::timeout(WITHDRAW_TIMEOUT, once)
            .await
            .map_err(|_| {
                format!(
                    "the daemon did not answer within {} s",
                    WITHDRAW_TIMEOUT.as_secs()
                )
            })?
    }

    /// The failure of a daemon that did not come back within the patience.
    fn gave_up(&self, why: &str) -> Failure {
        Failure::new(
            exit::NOT_RUNNING,
            format!(
                "the daemon did not come back within {} s, so {} is not asked for again ({why})",
                self.patience.as_secs(),
                self.names,
            ),
        )
    }

    /// Connects again, every [`POLL`], until `patience` has passed since `since`.
    async fn reconnect(&mut self, since: Instant) -> Result<(), Failure> {
        loop {
            match (self.connect)().await {
                Ok((client, operator)) => {
                    self.client = client;
                    self.operator = operator;
                    return Ok(());
                }
                // A daemon that answers but speaks another API version will not change.
                Err(e) if e.code == exit::VERSION => return Err(e),
                Err(e) if since.elapsed() >= self.patience => return Err(self.gave_up(&e.message)),
                Err(_) => tokio::time::sleep(POLL).await,
            }
        }
    }
}

/// Runs `command` while the lease is held: its exit code. On Unix a SIGTERM or SIGHUP to
/// `bosun` meanwhile is passed on to the command, and `bosun` keeps waiting for it. Past
/// `timeout` the command's process tree is killed and, once it ended, the code is
/// [`exit::TIMED_OUT`].
async fn run_under_lease(command: &[String], timeout: Option<&Span>) -> Result<i32, Failure> {
    let mut stops = Stops::new()?;
    let mut child = spawn_command(
        command,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    )?;
    // The command's pid stays its own until `wait` returns: the `Child` is not waited yet (on
    // Windows it holds the process handle, so the pid is not reused).
    let pid = child.id();
    let waited = tokio::task::spawn_blocking(move || child.wait());
    tokio::pin!(waited);
    let kill_at = if bosun_mutant::mutant!("mutant_cli_with_timeout_ignored") {
        // Mutant (`mutant_cli_with_timeout_ignored`): `--timeout` is ignored and the command
        // runs as long as it likes.
        None
    } else {
        timeout.map(|t| tokio::time::Instant::now() + t.duration)
    };
    let mut timed_out = false;
    let status = loop {
        tokio::select! {
            biased;
            status = &mut waited => break status,
            signal = stops.recv() => forward(pid, signal),
            () = until(kill_at), if !timed_out => {
                timed_out = true;
                let limit = timeout.map_or("", |t| t.text.as_str());
                match kill_tree(pid) {
                    Ok(()) => eprintln!(
                        "bosun: the command ran past --timeout {limit}; its process tree was killed"
                    ),
                    Err(e) => eprintln!(
                        "bosun: the command ran past --timeout {limit}, but its process tree \
                         could not be killed ({e}); waiting for it to end"
                    ),
                }
            }
        }
    };
    let status = status
        .map_err(|e| Failure::new(exit::FAILED, e.to_string()))?
        .map_err(|e| Failure::new(exit::FAILED, format!("waiting for the command: {e}")))?;
    if timed_out {
        return Ok(i32::from(exit::TIMED_OUT));
    }
    Ok(exit_code(status))
}

/// Kills the process tree of `pid`: on Windows `taskkill /T /F` (from `%SystemRoot%`, not
/// `PATH`), which follows parent pids and so misses a descendant whose parent already ended;
/// on Unix `SIGKILL` to `pid` alone, through `kill`.
pub(crate) fn kill_tree(pid: u32) -> Result<(), String> {
    #[cfg(windows)]
    let mut kill = {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        #[allow(
            clippy::disallowed_methods,
            reason = "the CLI ends the process tree of the command it started"
        )]
        let mut kill = std::process::Command::new(taskkill);
        if bosun_mutant::mutant!("mutant_cli_with_timeout_kills_only_the_command") {
            // Mutant (`mutant_cli_with_timeout_kills_only_the_command`): no `/T`, so the
            // command's children run on.
            kill.arg("/F");
        } else {
            kill.args(["/T", "/F"]);
        }
        kill.arg("/PID").arg(pid.to_string());
        kill
    };
    #[cfg(not(windows))]
    let mut kill = {
        #[allow(
            clippy::disallowed_methods,
            reason = "the CLI ends the command it started"
        )]
        let mut kill = std::process::Command::new("kill");
        kill.arg("-KILL").arg(pid.to_string());
        kill
    };
    let output = kill
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Runs `command` with inherited standard streams and waits for it: its exit code. The program
/// is looked up in the process's own `PATH` (and `PATHEXT` on Windows).
fn run_command(command: &[String]) -> Result<i32, Failure> {
    run_command_in(
        command,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    )
}

/// [`run_command`] with the search path given: `path` and `pathext` stand for `PATH` and
/// `PATHEXT` (only Windows reads them; elsewhere the standard library searches `PATH`).
fn run_command_in(
    command: &[String],
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<i32, Failure> {
    let status = spawn_command(command, path, pathext)?
        .wait()
        .map_err(|e| Failure::new(exit::FAILED, format!("waiting for the command: {e}")))?;
    Ok(exit_code(status))
}

/// Starts `command` with inherited standard streams.
fn spawn_command(
    command: &[String],
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<std::process::Child, Failure> {
    let (program, rest) = command
        .split_first()
        .ok_or_else(|| Failure::new(exit::USAGE, "no command after --"))?;
    let resolved = if cfg!(windows) {
        windows_program(program, path, pathext)
    } else {
        let _ = (path, pathext);
        None
    };
    #[allow(
        clippy::disallowed_methods,
        reason = "`bosun with` runs the user's command in the user's console"
    )]
    let spawned = match &resolved {
        Some(full) => std::process::Command::new(full).args(rest).spawn(),
        None => std::process::Command::new(program).args(rest).spawn(),
    };
    spawned.map_err(|e| Failure::new(exit::FAILED, format!("cannot run {program}: {e}")))
}

/// The full path `program` runs as on Windows, `path` and `pathext` standing for `PATH` and
/// `PATHEXT`: Git for Windows' shell for a bare `bash` or `sh` ([`git_shell_name`]), else
/// what [`resolve`] finds. `None` means "spawn `program` as given".
fn windows_program(
    program: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(shell) = git_shell_name(program)
        && !bosun_mutant::mutant!("mutant_cli_with_shell_from_path")
    {
        // Mutant (`mutant_cli_with_shell_from_path`): `bash` and `sh` are looked up through
        // `PATH` like any program, so the first `bash.exe` there (WSL's launcher) runs.
        if let Some(found) = bosun_config::tools::git_shell(shell, path) {
            return Some(found);
        }
    }
    resolve(program, path, pathext, Path::is_file)
}

/// `bash` or `sh` when `program` is that shell by a bare name (ASCII case-insensitive, with or
/// without `.exe`); `None` for anything else, a path to one included.
fn git_shell_name(program: &str) -> Option<&'static str> {
    let stem = program
        .len()
        .checked_sub(4)
        .and_then(|at| Some((program.get(..at)?, program.get(at..)?)))
        .filter(|(_, ext)| ext.eq_ignore_ascii_case(".exe"))
        .map_or(program, |(stem, _)| stem);
    ["bash", "sh"]
        .into_iter()
        .find(|shell| stem.eq_ignore_ascii_case(shell))
}

/// The extensions a bare program name is tried with when `PATHEXT` is unset or empty.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The full path a bare program name stands for, found as the Windows shell finds it: in each
/// directory of `path` (`;`-separated, in order), `program` with each extension of `pathext`
/// (in order, in lower case; [`DEFAULT_PATHEXT`] when it is unset or empty). The first that
/// `exists` wins.
///
/// `None` means "spawn `program` as given": a name with a path separator or a drive (`.\npm`,
/// `C:\x\npm`, `bin/npm`) or with an extension (`npm.cmd`) is not searched, and neither is a
/// name found nowhere (spawning it then reports it is not found).
fn resolve(
    program: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if bosun_mutant::mutant!("mutant_cli_with_no_pathext") {
        // Mutant (`mutant_cli_with_no_pathext`): the program is spawned as given, so a `.cmd`
        // or `.bat` is not found.
        return None;
    }
    if program.is_empty()
        || program.contains(['/', '\\', ':'])
        || Path::new(program).extension().is_some()
    {
        return None;
    }
    let pathext = pathext
        .and_then(OsStr::to_str)
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(DEFAULT_PATHEXT);
    // Lower case, as the files are usually named (`npm.cmd`); Windows file names ignore case.
    let extensions: Vec<String> = pathext
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_lowercase)
        .collect();
    let path = path?.to_str()?;
    path.split(';')
        .map(|d| d.trim().trim_matches('"'))
        .filter(|d| !d.is_empty())
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| Path::new(dir).join(format!("{program}{ext}")))
        })
        .find(|candidate| exists(candidate))
}

/// SIGTERM and SIGHUP, taken from their default action while the command runs, to be passed on.
#[cfg(unix)]
struct Stops {
    term: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Stops {
    fn new() -> Result<Self, Failure> {
        use tokio::signal::unix::{SignalKind, signal};
        let failed = |e: std::io::Error| Failure::new(exit::FAILED, format!("signals: {e}"));
        if bosun_mutant::mutant!("mutant_cli_with_no_signal_forward") {
            // Mutant (`mutant_cli_with_no_signal_forward`): SIGTERM and SIGHUP are not caught,
            // so `bosun` dies of them and the command runs on without the lease.
            return Ok(Self {
                term: signal(SignalKind::user_defined1()).map_err(failed)?,
                hangup: signal(SignalKind::user_defined2()).map_err(failed)?,
            });
        }
        Ok(Self {
            term: signal(SignalKind::terminate()).map_err(failed)?,
            hangup: signal(SignalKind::hangup()).map_err(failed)?,
        })
    }

    /// The next stop: the `kill` option naming it.
    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            Some(()) = self.term.recv() => "-TERM",
            Some(()) = self.hangup.recv() => "-HUP",
            else => std::future::pending::<&'static str>().await,
        }
    }
}

/// Elsewhere there is nothing to pass on: no stop ever comes.
#[cfg(not(unix))]
struct Stops;

#[cfg(not(unix))]
impl Stops {
    #[expect(clippy::unnecessary_wraps, reason = "the Unix one can fail")]
    fn new() -> Result<Self, Failure> {
        Ok(Self)
    }

    async fn recv(&mut self) -> &'static str {
        std::future::pending().await
    }
}

/// Never called: [`Stops::recv`] never returns here.
#[cfg(not(unix))]
fn forward(_pid: u32, _signal: &str) {}

/// Sends `signal` (`-TERM`, `-HUP`) to the command's pid alone, never to a process group.
#[cfg(unix)]
fn forward(pid: u32, signal: &str) {
    #[allow(
        clippy::disallowed_methods,
        reason = "the CLI forwards a signal from the user's console"
    )]
    let sent = std::process::Command::new("kill")
        .arg(signal)
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .status();
    if !sent.as_ref().is_ok_and(ExitStatus::success) {
        eprintln!("bosun: cannot pass {signal} on to the command (pid {pid}): {sent:?}");
    }
}

/// A command's status as its exit code: its own code, or 128 + the signal that killed it.
fn exit_code(status: ExitStatus) -> i32 {
    if bosun_mutant::mutant!("mutant_cli_with_exit_zero") {
        // Mutant (`mutant_cli_with_exit_zero`): every status maps to 0.
        return 0;
    }
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    i32::from(exit::FAILED)
}

/// Where Ctrl-C comes from: [`Interrupts`], or a test's stand-in.
trait Interrupt {
    /// The next Ctrl-C. Cancel-safe: dropping the future loses no interrupt.
    fn recv(&mut self) -> impl Future<Output = ()>;
}

/// Ctrl-C, taken from the default handler for the whole run: while the command runs it gets
/// the interrupt itself, and `bosun` stays to release the lease.
struct Interrupts {
    #[cfg(unix)]
    inner: tokio::signal::unix::Signal,
    #[cfg(windows)]
    inner: tokio::signal::windows::CtrlC,
}

impl Interrupts {
    fn new() -> Result<Self, Failure> {
        let failed = |e: std::io::Error| Failure::new(exit::FAILED, format!("Ctrl-C: {e}"));
        #[cfg(unix)]
        let inner = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .map_err(failed)?;
        #[cfg(windows)]
        let inner = tokio::signal::windows::ctrl_c().map_err(failed)?;
        Ok(Self { inner })
    }
}

impl Interrupt for Interrupts {
    async fn recv(&mut self) {
        if self.inner.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::{Cli, Command};

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("bosun").chain(args.iter().copied()))
    }

    #[test]
    fn resources_and_the_command_are_split_at_the_double_dash() {
        let cli = parse(&[
            "with", "rig", "target", "--", "cargo", "test", "--", "--exact", "x",
        ])
        .unwrap();
        let Command::With(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(args.resources, ["rig", "target"]);
        assert_eq!(args.command, ["cargo", "test", "--", "--exact", "x"]);
        assert_eq!(args.repo, None);

        let cli = parse(&[
            "--identity",
            "work",
            "with",
            "--repo",
            "demo",
            "rig",
            "--",
            "make",
        ])
        .unwrap();
        let Command::With(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(args.repo.as_deref(), Some("demo"));
        assert_eq!(args.resources, ["rig"]);
        assert_eq!(args.command, ["make"]);
        assert_eq!(cli.global.identity.as_deref(), Some("work"));
        assert_eq!((&args.wait, &args.timeout), (&None, &None));

        let cli = parse(&[
            "with",
            "--wait",
            "0s",
            "--timeout",
            "5m",
            "rig",
            "--",
            "make",
        ])
        .unwrap();
        let Command::With(args) = &cli.command else {
            panic!("{cli:?}");
        };
        assert_eq!(args.wait.as_ref().map(|w| w.duration), Some(Duration::ZERO));
        assert_eq!(
            args.timeout.as_ref().map(|t| t.duration),
            Some(Duration::from_secs(300))
        );

        for bad in [
            &["with", "--", "cargo", "test"][..],
            &["with", "rig"],
            &["with", "rig", "--"],
            &["with"],
            &["with", "--timeout", "0s", "rig", "--", "make"],
            &["with", "--wait", "soon", "rig", "--", "make"],
        ] {
            let error = parse(bad).expect_err(&format!("{bad:?}"));
            assert!(error.use_stderr(), "{bad:?}: a usage error, not help");
        }
    }

    #[test]
    fn the_commands_exit_code_is_the_clis() {
        let git = |args: &[&str]| -> Vec<String> {
            std::iter::once("git")
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect()
        };
        let failing = run_command(&git(&["no-such-subcommand-of-git"])).unwrap();
        assert_ne!(failing, 0, "git with an unknown subcommand exits non-zero");
        let direct = std::process::Command::new("git")
            .arg("no-such-subcommand-of-git")
            .output()
            .unwrap();
        assert_eq!(Some(failing), direct.status.code(), "the child's own code");
        assert_eq!(run_command(&git(&["--version"])).unwrap(), 0);
        assert!(run_command(&["no-such-program-of-bosun".to_owned()]).is_err());
    }

    /// A stand-in daemon, in process: it answers `hello`, `lease.acquire` from a script and
    /// `lease.release`, refuses a lease call without the current generation's operator token,
    /// and restarts (drops every connection, bumps its generation) when the script says so. It
    /// can also drop every lease call unanswered, answer `lease.acquire` late, or stop.
    mod stand_in {
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};

        use bosun_api::rpc::{ErrorObject, Request, Response};
        use bosun_api::{API_VERSION, AcquireResult, HelloResult, ReleaseResult};
        use bosun_client::framing;
        use tokio::io::{BufReader, DuplexStream};

        use super::*;

        /// One answer to `lease.acquire`.
        #[derive(Debug, Clone, Copy)]
        pub(super) struct Answer {
            pub(super) granted: bool,
            /// Restart after answering, then refuse this many connects (`usize::MAX`: it never
            /// comes back).
            pub(super) restart: Option<usize>,
        }

        /// A lease call the stand-in received.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub(super) struct Received {
            /// The generation of the daemon that received it.
            pub(super) generation: u32,
            /// The connection it came on, counted from 1 across generations.
            pub(super) connection: u32,
            pub(super) method: String,
            pub(super) operator: String,
            pub(super) pid: u32,
            pub(super) accepted: bool,
        }

        struct State {
            generation: u32,
            /// Connects still refused.
            down: usize,
            script: VecDeque<Answer>,
            log: Vec<Received>,
            connections: u32,
            /// Close the connection on a lease call instead of answering it.
            drop_leases: bool,
            /// Answer `lease.acquire` this late.
            late: Duration,
        }

        #[derive(Clone)]
        pub(super) struct StandIn(Arc<Mutex<State>>);

        /// The operator token of a generation.
        pub(super) fn token(generation: u32) -> String {
            format!("bosun-operator-gen{generation}")
        }

        impl StandIn {
            /// Generation 1, up, with `script` (once it is spent every ask is granted).
            pub(super) fn new(script: &[Answer]) -> Self {
                Self(Arc::new(Mutex::new(State {
                    generation: 1,
                    down: 0,
                    script: script.iter().copied().collect(),
                    log: Vec::new(),
                    connections: 0,
                    drop_leases: false,
                    late: Duration::ZERO,
                })))
            }

            /// From now on every lease call is dropped unanswered (`hello` still is answered).
            pub(super) fn drop_leases(&self) {
                self.0.lock().unwrap().drop_leases = true;
            }

            /// From now on `lease.acquire` is answered `late`.
            pub(super) fn answer_late(&self, late: Duration) {
                self.0.lock().unwrap().late = late;
            }

            /// Goes away for good: every connection drops and no connect succeeds.
            pub(super) fn stop(&self) {
                let mut state = self.0.lock().unwrap();
                state.generation += 1;
                state.down = usize::MAX;
            }

            pub(super) fn log(&self) -> Vec<Received> {
                self.0.lock().unwrap().log.clone()
            }

            /// The connector `with_daemon` takes.
            pub(super) async fn connect(self) -> Result<(Client, String), Failure> {
                let generation = {
                    let mut state = self.0.lock().unwrap();
                    if state.down > 0 {
                        state.down -= 1;
                        return Err(Failure::from(Error::NotRunning {
                            endpoint: "the stand-in".to_owned(),
                        }));
                    }
                    state.connections += 1;
                    (state.generation, state.connections)
                };
                let (near, far) = tokio::io::duplex(64 * 1024);
                tokio::spawn(self.serve(generation, far));
                let client = Client::over(Box::new(near)).await?;
                Ok((client, token(generation.0)))
            }

            /// Serves one connection (of a generation, and its number) until the client goes or
            /// the daemon restarts.
            async fn serve(self, (generation, connection): (u32, u32), far: DuplexStream) {
                let (read, mut write) = tokio::io::split(far);
                let mut read = BufReader::new(read);
                while let Ok(Some(line)) = framing::read_line(&mut read).await {
                    let request: Request = serde_json::from_str(&line).unwrap();
                    let id = request.id.clone().unwrap();
                    let (response, restart, late) = {
                        let mut state = self.0.lock().unwrap();
                        if state.generation != generation
                            || (state.drop_leases && request.method.starts_with("lease."))
                        {
                            // This daemon is gone, or drops the call.
                            return;
                        }
                        let late = if request.method == "lease.acquire" {
                            state.late
                        } else {
                            Duration::ZERO
                        };
                        let (response, restart) =
                            Self::answer(&mut state, (generation, connection), &request, id);
                        (response, restart, late)
                    };
                    tokio::time::sleep(late).await;
                    if framing::write_message(&mut write, &response).await.is_err() {
                        return;
                    }
                    if restart {
                        // Dropping both halves closes the connection.
                        return;
                    }
                }
            }

            /// The response to `request`, and whether the daemon restarts after it.
            fn answer(
                state: &mut State,
                (generation, connection): (u32, u32),
                request: &Request,
                id: serde_json::Value,
            ) -> (Response, bool) {
                let method = request.method.as_str();
                if method == "hello" {
                    let hello = HelloResult {
                        api_version: API_VERSION,
                        daemon_version: "0.0.0".to_owned(),
                        pid: 1,
                    };
                    return (
                        Response::result(id, serde_json::to_value(hello).unwrap()),
                        false,
                    );
                }
                if method != "lease.acquire" && method != "lease.release" {
                    let unknown = ErrorObject::new(code::METHOD_NOT_FOUND, "not served here");
                    return (Response::error(id, unknown), false);
                }
                let operator = request.params["operator"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let pid = request.params["pid"].as_u64().unwrap_or_default();
                let accepted = operator == token(generation);
                state.log.push(Received {
                    generation,
                    connection,
                    method: method.to_owned(),
                    operator,
                    pid: u32::try_from(pid).unwrap(),
                    accepted,
                });
                if !accepted {
                    let refused =
                        ErrorObject::new(code::UNAUTHORIZED, "the operator token is not valid");
                    return (Response::error(id, refused), false);
                }
                if method == "lease.release" {
                    let released = ReleaseResult { released: true };
                    return (
                        Response::result(id, serde_json::to_value(released).unwrap()),
                        false,
                    );
                }
                let answer = state.script.pop_front().unwrap_or(Answer {
                    granted: true,
                    restart: None,
                });
                if let Some(down) = answer.restart {
                    state.generation += 1;
                    state.down = down;
                }
                let result = AcquireResult {
                    granted: answer.granted,
                };
                (
                    Response::result(id, serde_json::to_value(result).unwrap()),
                    answer.restart.is_some(),
                )
            }
        }
    }

    use stand_in::{Answer, Received, StandIn, token};

    /// `with rig -- <command>`.
    fn with_args(command: &[&str]) -> WithArgs {
        WithArgs {
            repo: None,
            resources: vec!["rig".to_owned()],
            wait: None,
            timeout: None,
            command: command.iter().map(|&s| s.to_owned()).collect(),
        }
    }

    /// A Ctrl-C when a future is done (never, without one).
    struct CtrlC(Option<std::pin::Pin<Box<dyn Future<Output = ()>>>>);

    impl Interrupt for CtrlC {
        async fn recv(&mut self) {
            match &mut self.0 {
                Some(when) => {
                    when.await;
                    self.0 = None;
                }
                None => std::future::pending().await,
            }
        }
    }

    /// Runs `with_daemon` against `daemon` with `patience` and no Ctrl-C.
    async fn with_stand_in(
        daemon: &StandIn,
        command: &[&str],
        patience: Duration,
    ) -> Result<i32, Failure> {
        with_ctrl_c(daemon, command, patience, CtrlC(None)).await
    }

    /// Runs `with_daemon` against `daemon` with `patience` and Ctrl-C from `ctrl_c`.
    async fn with_ctrl_c(
        daemon: &StandIn,
        command: &[&str],
        patience: Duration,
        ctrl_c: CtrlC,
    ) -> Result<i32, Failure> {
        with_these(daemon, &with_args(command), patience, ctrl_c).await
    }

    /// Runs `with_daemon` with `args` against `daemon`, with `patience` and Ctrl-C from
    /// `ctrl_c`.
    async fn with_these(
        daemon: &StandIn,
        args: &WithArgs,
        patience: Duration,
        ctrl_c: CtrlC,
    ) -> Result<i32, Failure> {
        let daemon = daemon.clone();
        with_daemon(
            args,
            "demo".to_owned(),
            move || daemon.clone().connect(),
            patience,
            || Ok(ctrl_c),
        )
        .await
    }

    /// Never granted: the script refuses `n` asks.
    fn refused(n: usize) -> Vec<Answer> {
        vec![
            Answer {
                granted: false,
                restart: None,
            };
            n
        ]
    }

    /// #191: a daemon that answers `hello` but drops every lease call makes every reconnect
    /// succeed; the patience still ends the wait with exit code 4, the command not run.
    #[tokio::test]
    async fn a_daemon_that_keeps_dropping_the_call_ends_the_wait_within_the_patience() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let daemon = StandIn::new(&[]);
        daemon.drop_leases();
        let started = Instant::now();
        let ran_arg = ran.to_str().unwrap();
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            with_stand_in(
                &daemon,
                &["git", "init", "-q", ran_arg],
                Duration::from_secs(1),
            ),
        )
        .await
        .expect("the patience ends the retries");
        let failure = ended.unwrap_err();
        assert_eq!(failure.code, exit::NOT_RUNNING, "{failure:?}");
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert!(!ran.exists(), "the command did not run");
    }

    /// #191: Ctrl-C while a poll's reply is still unread withdraws the request on a connection
    /// of its own, and the daemon accepts it there.
    #[tokio::test]
    async fn ctrl_c_mid_call_withdraws_on_a_connection_of_its_own() {
        let daemon = StandIn::new(&refused(100));
        daemon.answer_late(Duration::from_millis(500));
        let watched = daemon.clone();
        // Ctrl-C once the second ask has arrived: its reply is late, so still unread.
        let ctrl_c = CtrlC(Some(Box::pin(async move {
            while accepted(&watched.log(), 1, "lease.acquire").len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })));
        let code = tokio::time::timeout(
            Duration::from_secs(10),
            with_ctrl_c(&daemon, &["git", "--version"], RECONNECT_PATIENCE, ctrl_c),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(code, INTERRUPTED);
        let log = daemon.log();
        let asked = accepted(&log, 1, "lease.acquire");
        let released = accepted(&log, 1, "lease.release");
        assert_eq!(released.len(), 1, "{log:#?}");
        assert!(
            asked.iter().all(|a| a.connection != released[0].connection),
            "{log:#?}"
        );
    }

    /// #191: Ctrl-C while waiting on a daemon that then goes away ends `bosun` within the
    /// withdrawal's few seconds, not the patience for a lost daemon, and does not claim the
    /// request was withdrawn.
    #[tokio::test]
    async fn ctrl_c_with_the_daemon_gone_ends_within_the_withdrawal_timeout() {
        let daemon = StandIn::new(&refused(100));
        let gone = daemon.clone();
        let ctrl_c = CtrlC(Some(Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            gone.stop();
        })));
        let started = Instant::now();
        let code = tokio::time::timeout(
            Duration::from_secs(10),
            with_ctrl_c(&daemon, &["git", "--version"], RECONNECT_PATIENCE, ctrl_c),
        )
        .await
        .expect("the withdrawal is one short attempt")
        .unwrap();
        assert_eq!(code, INTERRUPTED);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(accepted(&daemon.log(), 2, "lease.release"), []);
    }

    #[test]
    fn withdrawn_is_said_only_when_the_daemon_answered() {
        assert_eq!(
            withdrawal_note("rig", &Ok(())),
            "interrupted; the request for rig is withdrawn"
        );
        let failed = withdrawal_note("rig", &Err("the daemon is not running".to_owned()));
        assert!(failed.contains("may not be withdrawn"), "{failed}");
        assert!(failed.contains("the daemon is not running"), "{failed}");
    }

    /// #191: a token refused although the daemon did not restart (the token read again is the
    /// same) is the refusal, and no restart is said.
    #[tokio::test]
    async fn a_refused_token_that_did_not_change_says_no_restart() {
        let stand_in = StandIn::new(&[]);
        let connect = move || {
            let stand_in = stand_in.clone();
            async move {
                let (client, _) = stand_in.connect().await?;
                Ok((client, "bosun-operator-stale".to_owned()))
            }
        };
        let (client, operator) = connect().await.unwrap();
        let mut daemon = Daemon {
            client,
            operator,
            connect,
            patience: RECONNECT_PATIENCE,
            names: "rig".to_owned(),
            restarts: 0,
        };
        let failure = daemon
            .call::<method::LeaseRelease>(|operator| ReleaseParams {
                operator: operator.to_owned(),
                pid: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(daemon.restarts, 0);
        assert!(failure.message.contains("not valid"), "{failure:?}");
    }

    fn accepted(log: &[Received], generation: u32, method: &str) -> Vec<Received> {
        log.iter()
            .filter(|r| r.generation == generation && r.method == method && r.accepted)
            .cloned()
            .collect()
    }

    #[tokio::test]
    async fn the_release_after_a_daemon_restart_reaches_the_new_daemon_with_its_token() {
        let daemon = StandIn::new(&[Answer {
            granted: true,
            restart: Some(0),
        }]);
        let code = with_stand_in(&daemon, &["git", "--version"], RECONNECT_PATIENCE)
            .await
            .unwrap();
        assert_eq!(code, 0);
        let log = daemon.log();
        let released = accepted(&log, 2, "lease.release");
        assert_eq!(
            released,
            [Received {
                generation: 2,
                connection: 2,
                method: "lease.release".to_owned(),
                operator: token(2),
                pid: std::process::id(),
                accepted: true,
            }],
            "{log:#?}"
        );
        assert!(
            !log.iter()
                .any(|r| r.generation == 2 && r.operator == token(1) && r.accepted),
            "{log:#?}"
        );
    }

    #[tokio::test]
    async fn a_wait_that_loses_the_daemon_asks_the_restarted_one_and_runs_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let daemon = StandIn::new(&[
            Answer {
                granted: false,
                restart: None,
            },
            Answer {
                granted: false,
                restart: Some(3),
            },
        ]);
        let ran_arg = ran.to_str().unwrap();
        let code = with_stand_in(&daemon, &["git", "init", "-q", ran_arg], RECONNECT_PATIENCE)
            .await
            .unwrap();
        assert_eq!(code, 0);
        assert!(ran.join(".git").is_dir(), "the command ran");
        let log = daemon.log();
        let asked = accepted(&log, 2, "lease.acquire");
        assert!(
            !asked.is_empty() && asked.iter().all(|r| r.operator == token(2)),
            "{log:#?}"
        );
        let released = accepted(&log, 2, "lease.release");
        assert_eq!(released.len(), 1, "{log:#?}");
        assert_eq!(released[0].operator, token(2));
        assert_eq!(released[0].pid, std::process::id());
    }

    #[tokio::test]
    async fn a_daemon_that_does_not_come_back_ends_the_wait_without_running_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let daemon = StandIn::new(&[Answer {
            granted: false,
            restart: Some(usize::MAX),
        }]);
        let started = Instant::now();
        let ran_arg = ran.to_str().unwrap();
        let failure = with_stand_in(
            &daemon,
            &["git", "init", "-q", ran_arg],
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(failure.code, exit::NOT_RUNNING, "{failure:?}");
        assert!(failure.message.contains("rig"), "{failure:?}");
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
        assert!(!ran.exists(), "the command did not run");
    }

    /// `with rig --wait <wait> -- <command>`.
    fn waiting(wait: &str, command: &[&str]) -> WithArgs {
        WithArgs {
            wait: Some(crate::time::parse_wait(wait).unwrap()),
            ..with_args(command)
        }
    }

    /// #207: past `--wait` the request is withdrawn (an accepted `lease.release` after the last
    /// `lease.acquire`), the command is not run and the exit code is 75; `--wait 0s` asks once
    /// and does not wait; a grant within the bound runs the command.
    #[tokio::test]
    async fn a_wait_past_its_bound_withdraws_and_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let ran_arg = ran.to_str().unwrap();
        let command = ["git", "init", "-q", ran_arg];
        let pid = std::process::id();

        for (wait, at_least, at_most) in [
            ("1s", Duration::from_secs(1), Duration::from_secs(10)),
            ("0s", Duration::ZERO, Duration::from_millis(900)),
        ] {
            let daemon = StandIn::new(&refused(10_000));
            let started = Instant::now();
            let code = tokio::time::timeout(
                Duration::from_secs(10),
                with_these(
                    &daemon,
                    &waiting(wait, &command),
                    RECONNECT_PATIENCE,
                    CtrlC(None),
                ),
            )
            .await
            .expect("--wait bounds the wait")
            .unwrap();
            let elapsed = started.elapsed();
            assert_eq!(code, i32::from(exit::NOT_GRANTED), "--wait {wait}");
            assert!(
                elapsed >= at_least && elapsed < at_most,
                "--wait {wait}: {elapsed:?}"
            );
            assert!(!ran.exists(), "--wait {wait}: the command did not run");
            let log = daemon.log();
            let last_ask = log
                .iter()
                .rposition(|r| r.method == "lease.acquire")
                .expect("asked");
            assert!(
                log[last_ask..]
                    .iter()
                    .any(|r| r.method == "lease.release" && r.pid == pid && r.accepted),
                "--wait {wait}: withdrawn after the last ask: {log:#?}"
            );
            if wait == "0s" {
                let asks = log.iter().filter(|r| r.method == "lease.acquire").count();
                assert_eq!(asks, 1, "--wait 0s asks once: {log:#?}");
            }
        }

        // Granted on the third ask, well within the bound: the command runs.
        let daemon = StandIn::new(&refused(2));
        let code = tokio::time::timeout(
            Duration::from_secs(10),
            with_these(
                &daemon,
                &waiting("10s", &command),
                RECONNECT_PATIENCE,
                CtrlC(None),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(code, 0);
        assert!(ran.join(".git").is_dir(), "the command ran");
    }

    /// #207: past `--timeout` the command's process tree is killed (the child `cmd` it started
    /// too, which would write `marker` 3 s in), the lease is released and the exit code is 124.
    /// `ping -n <n> 127.0.0.1` stands in for `sleep`: Windows has no `sleep`, `timeout /t`
    /// refuses to run with redirected input ("Input redirection is not supported"), and `ping`
    /// waits about a second between its echoes on any console or none.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_command_past_its_timeout_is_killed_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hang.cmd");
        let marker = dir.path().join("marker");
        std::fs::write(
            &script,
            "@start \"\" /b cmd /c \"ping -n 4 127.0.0.1 >nul & echo late> \"%~dp0marker\"\"\r\n\
             @ping -n 60 127.0.0.1 >nul\r\n",
        )
        .unwrap();
        let daemon = StandIn::new(&[]);
        let args = WithArgs {
            timeout: Some(crate::time::parse_timeout("1s").unwrap()),
            ..with_args(&[script.to_str().unwrap()])
        };
        let code = tokio::time::timeout(
            Duration::from_secs(15),
            with_these(&daemon, &args, RECONNECT_PATIENCE, CtrlC(None)),
        )
        .await
        .expect("--timeout ends the command")
        .unwrap();
        assert_eq!(code, i32::from(exit::TIMED_OUT));
        let log = daemon.log();
        assert!(
            log.last().is_some_and(|r| r.method == "lease.release"
                && r.pid == std::process::id()
                && r.accepted),
            "released after the kill: {log:#?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!marker.exists(), "the command's child was killed with it");
    }

    /// #207: on Windows `bash` and `sh` at the head of a command are Git for Windows' shells,
    /// of the installation `git.exe` on `PATH` belongs to, not the first `bash.exe` on `PATH`
    /// (often WSL's launcher); anything else still resolves through `PATHEXT`, and a path is
    /// spawned as given. `PATH` is passed in, never the process's own.
    #[cfg(windows)]
    #[test]
    fn bash_and_sh_are_git_for_windows_not_the_first_on_path() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let git = root.path().join("git");
        for dir in [&first, &git.join("cmd"), &git.join("bin")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for file in [
            first.join("bash.exe"),
            first.join("sh.exe"),
            first.join("npm.cmd"),
            git.join("cmd").join("git.exe"),
            git.join("bin").join("bash.exe"),
            git.join("bin").join("sh.exe"),
        ] {
            std::fs::write(file, "").unwrap();
        }
        let path = std::env::join_paths([&first, &git.join("cmd")]).unwrap();
        let pathext = std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD");
        let program = |name: &str| windows_program(name, Some(&path), Some(&pathext));

        for (name, shell) in [
            ("bash", "bash.exe"),
            ("sh", "sh.exe"),
            ("BASH.EXE", "bash.exe"),
            ("Sh.exe", "sh.exe"),
        ] {
            assert_eq!(program(name), Some(git.join("bin").join(shell)), "{name}");
        }
        assert_eq!(program("npm"), Some(first.join("npm.cmd")));
        assert_eq!(program(r".\bash"), None, "a path is spawned as given");
        assert_eq!(git_shell_name("bashful"), None);
        assert_eq!(git_shell_name(r"C:\x\bash.exe"), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_program_is_resolved_through_pathext() {
        use std::collections::HashSet;
        use std::ffi::OsString;

        let found = |files: &[&str]| {
            let files: HashSet<PathBuf> = files.iter().map(PathBuf::from).collect();
            move |p: &Path| files.contains(p)
        };
        let path = OsString::from(r"C:\one;C:\two");
        let pathext = OsString::from(".COM;.EXE;.BAT;.CMD");
        let path = Some(path.as_os_str());
        let ext = Some(pathext.as_os_str());

        // Only the second directory holds it, as a `.cmd`.
        assert_eq!(
            resolve("npm", path, ext, found(&[r"C:\two\npm.cmd"])),
            Some(PathBuf::from(r"C:\two\npm.cmd"))
        );
        // The directory order comes first: an `.exe` earlier on the path wins over a `.cmd`
        // later, and within one directory PATHEXT's order decides.
        assert_eq!(
            resolve(
                "npm",
                path,
                ext,
                found(&[r"C:\one\npm.exe", r"C:\two\npm.cmd"])
            ),
            Some(PathBuf::from(r"C:\one\npm.exe"))
        );
        assert_eq!(
            resolve(
                "npm",
                path,
                ext,
                found(&[r"C:\two\npm.cmd", r"C:\two\npm.exe"])
            ),
            Some(PathBuf::from(r"C:\two\npm.exe"))
        );
        // A name with an extension, a path or a drive is spawned as given: not searched.
        let everything = |_: &Path| true;
        for given in ["npm.cmd", r".\npm", r"C:\x\npm", "bin/npm", ""] {
            assert_eq!(resolve(given, path, ext, everything), None, "{given:?}");
        }
        // Found nowhere: spawned as given, which reports it is not found.
        assert_eq!(resolve("npm", path, ext, found(&[])), None);
        assert_eq!(resolve("npm", None, ext, everything), None);
        // An empty or unset PATHEXT falls back to the default list.
        let empty = OsString::new();
        for pathext in [Some(empty.as_os_str()), None] {
            assert_eq!(
                resolve("npm", path, pathext, found(&[r"C:\two\npm.bat"])),
                Some(PathBuf::from(r"C:\two\npm.bat")),
                "{pathext:?}"
            );
        }
        // An extension outside PATHEXT is not tried.
        let only_exe = OsString::from(".EXE");
        assert_eq!(
            resolve(
                "npm",
                path,
                Some(only_exe.as_os_str()),
                found(&[r"C:\two\npm.cmd"])
            ),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_cmd_file_runs_and_its_exit_code_is_the_clis() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("exit7.cmd");
        std::fs::write(&script, "@exit /b 7\r\n").unwrap();
        let pathext = std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD");

        // Its full path, with the process's own search path.
        let full = vec![script.to_str().unwrap().to_owned()];
        assert_eq!(run_command(&full).unwrap(), 7);
        // Its bare name, with only the temporary directory to search: the process's own PATH
        // is never changed.
        let bare = vec!["exit7".to_owned()];
        assert_eq!(
            run_command_in(
                &bare,
                Some(dir.path().as_os_str()),
                Some(pathext.as_os_str())
            )
            .unwrap(),
            7
        );
    }
}
