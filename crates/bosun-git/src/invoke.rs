//! The one `git` invoker (#7 "Git's own configuration", D3 of #7): every git command of the
//! daemon is built here.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The hooks directory every command is given: the null device, which is not a directory and
/// so holds no hook, and which nothing (an agent included) can plant a file in.
pub const NO_HOOKS: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The query used to discover the filter drivers visible to a Git command.
pub const FILTER_KEYS: &[&str] = &["config", "--name-only", "-z", "--get-regexp", r"^filter\."];

/// The command-line protection shared by the commit tool and the daemon's invoker.
///
/// These options cover reads of a session or verdict checkout (including status for clean
/// checks and ignored-file snapshots, diff and log, index and tree listings, and stash list)
/// and writes (including add, commit, the temporary-index snapshot, checkout, reset, clean
/// and rebase). Status and diff also get an explicit option so a per-submodule ignore setting
/// cannot override the default. Commands that inspect or write working-tree contents use the
/// filter overrides for their repository (see [`Git::for_checkout`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckoutOptions {
    filters: Option<Vec<String>>,
    allow_submodules: bool,
}

impl CheckoutOptions {
    /// Disables every driver from a NUL-delimited listing produced by [`FILTER_KEYS`].
    ///
    /// # Errors
    ///
    /// A driver's name cannot be passed to Git using a command-line option.
    pub fn disable_filters(&mut self, keys: &[u8]) -> Result<(), String> {
        let keys = std::str::from_utf8(keys).map_err(|_| "a filter driver name is not UTF-8")?;
        let drivers: std::collections::BTreeSet<_> = keys
            .split('\0')
            .filter_map(|key| key.strip_prefix("filter."))
            .filter_map(|rest| rest.rsplit_once('.').map(|(name, _)| name))
            .collect();
        let mut entries = Vec::new();
        for name in drivers {
            if name.contains(['=', '\n', '\r']) {
                return Err(format!("the filter driver {name:?} cannot be turned off"));
            }
            for var in ["clean=", "smudge=", "process=", "required=false"] {
                entries.push(format!("filter.{name}.{var}"));
            }
        }
        self.filters = Some(entries);
        Ok(())
    }

    /// Appends global options, before the Git subcommand.
    pub fn configure(&self, command: &mut Command, hooks_off: bool, fsmonitor_off: bool) {
        if hooks_off {
            command.args(["-c", &format!("core.hooksPath={NO_HOOKS}")]);
        }
        if fsmonitor_off {
            command.args(["-c", "core.fsmonitor=false"]);
        }
        if !self.allow_submodules {
            command.args([
                "-c",
                "diff.ignoreSubmodules=all",
                "-c",
                "submodule.recurse=false",
            ]);
        }
        for entry in self.filters.iter().flatten() {
            command.args(["-c", entry]);
        }
    }

    /// Appends the subcommand and its arguments, overriding submodule and diff driver settings
    /// for commands that accept those options.
    pub fn args(&self, command: &mut Command, args: &[&str]) {
        let Some((&subcommand, rest)) = args.split_first() else {
            return;
        };
        command.arg(subcommand);
        let diff = matches!(
            subcommand,
            "diff" | "diff-files" | "diff-index" | "log" | "show"
        );
        if (subcommand == "status" || diff) && !self.allow_submodules {
            command.arg("--ignore-submodules=all");
        } else if subcommand == "status" && self.allow_submodules {
            command.arg("--ignore-submodules=none");
        }
        if diff {
            command.args(["--no-ext-diff", "--no-textconv"]);
        }
        command.args(rest);
    }
}

/// A repository that git commands run in. See the crate documentation for what every command
/// is run with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Git {
    repo: PathBuf,
    checkout: CheckoutOptions,
}

impl Git {
    /// Commands in the repository (or worktree) at `repo`.
    #[must_use]
    pub fn new(repo: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            checkout: CheckoutOptions::default(),
        }
    }

    /// Protects commands that inspect or change working-tree contents by also turning off
    /// the filter drivers configured for this checkout.
    ///
    /// # Errors
    ///
    /// Git cannot list the filter configuration, or a driver cannot be turned off.
    pub fn for_checkout(&self) -> Result<Self, Error> {
        let mut git = self.clone();
        if git.checkout.filters.is_none() && !git.checkout.allow_submodules {
            let out = git.exec(FILTER_KEYS, None)?;
            if !matches!(out.status.code(), Some(0 | 1)) {
                return Err(git.failed(FILTER_KEYS, &out.stderr));
            }
            git.checkout
                .disable_filters(&out.stdout)
                .map_err(|e| git.unexpected(e))?;
        }
        Ok(git)
    }

    /// The invoker for a failed attempt's clean check and temporary-index snapshot.
    ///
    /// # Errors
    ///
    /// The filter configuration cannot be read or overridden.
    pub fn for_set_aside(repo: impl Into<PathBuf>) -> Result<Self, Error> {
        let mut git = Self::new(repo);
        // Mutant (`mutant_git_set_aside_reaches_submodules`): set-aside checks submodule dirt
        // with the checkout protections off.
        if bosun_mutant::mutant!("mutant_git_set_aside_reaches_submodules") {
            git.checkout.allow_submodules = true;
        }
        git.for_checkout()
    }

    /// The repository commands run in.
    #[must_use]
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The hardened `git` command, with no arguments of its own yet: `-C <repo>`, hooks and
    /// fsmonitor off, submodules ignored, no terminal prompt, no optional locks, none of the
    /// inherited variables that redirect git to another repository, standard input closed
    /// and both outputs piped.
    /// Callers that need more than [`Git::run`] and [`Git::optional`] start from this.
    ///
    /// Every command built here is counted by the [`crate::SpawnWatch`]es of its directory.
    #[must_use]
    pub fn command(&self) -> Command {
        self.build(true)
    }

    /// [`Git::command`] without its `core.hooksPath`, so that the repository's own setting
    /// shows (`rev-parse --git-path hooks`, [`crate::Hooks::locate`]): only for commands that
    /// never run a hook. Fsmonitor stays off.
    pub(crate) fn command_seeing_hooks_path(&self) -> Command {
        self.build(false)
    }

    fn build(&self, hooks_off: bool) -> Command {
        crate::spawns::note(&self.repo);
        let mut command = crate::child::command("git");
        command.arg("-C").arg(&self.repo);
        // Mutant (`mutant_git_repo_hooks`): the repository's own hooks and fsmonitor stay on.
        let hardened = !bosun_mutant::mutant!("mutant_git_repo_hooks");
        self.checkout
            .configure(&mut command, hooks_off && hardened, hardened);
        command.args([
            "-c",
            "commit.gpgSign=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ]);
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Runs `git args`, feeding it `stdin`; returns its standard output.
    ///
    /// # Errors
    ///
    /// `git` cannot be started, or it exits unsuccessfully.
    pub fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<String, Error> {
        self.run_in(self.command(), args, stdin)
    }

    /// Builds a command with its subcommand options, which the caller can give a custom
    /// environment (for example, a temporary index).
    #[must_use]
    pub fn command_with_args(&self, args: &[&str]) -> Command {
        let mut command = self.command();
        self.add_args(&mut command, args);
        command
    }

    fn add_args(&self, command: &mut Command, args: &[&str]) {
        crate::spawns::name(args);
        self.checkout.args(command, args);
    }

    /// [`Git::run`] with `command`, a [`Git::command`] the caller added to (an environment
    /// variable, say).
    pub(crate) fn run_in(
        &self,
        mut command: Command,
        args: &[&str],
        stdin: Option<&str>,
    ) -> Result<String, Error> {
        self.add_args(&mut command, args);
        let out = Self::exec_bytes(command, stdin.map(str::as_bytes))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(self.failed(args, &out.stderr))
        }
    }

    /// [`Git::run`] with bytes in and out: for output that need not be text (`cat-file
    /// --batch`).
    pub(crate) fn run_bytes(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        let out = Self::exec_bytes(self.command_with_args(args), stdin)?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(self.failed(args, &out.stderr))
        }
    }

    /// Runs a query that exits 1 with no output when there is nothing to report (`config
    /// --get`, `symbolic-ref --quiet`, `rev-parse --verify --quiet`): its trimmed output, or
    /// `None` on exit 1 or empty output.
    ///
    /// # Errors
    ///
    /// `git` cannot be started, or it exits with a status other than 0 and 1.
    pub fn optional(&self, args: &[&str]) -> Result<Option<String>, Error> {
        let out = self.exec(args, None)?;
        match out.status.code() {
            Some(0) => {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                Ok((!text.is_empty()).then_some(text))
            }
            Some(1) => Ok(None),
            _ => Err(self.failed(args, &out.stderr)),
        }
    }

    /// Runs a yes-or-no query that exits 0 for yes and 1 for no (`merge-base --is-ancestor`).
    ///
    /// # Errors
    ///
    /// `git` cannot be started, or it exits with a status other than 0 and 1.
    pub fn test(&self, args: &[&str]) -> Result<bool, Error> {
        let out = self.exec(args, None)?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(self.failed(args, &out.stderr)),
        }
    }

    /// An [`Error::Output`] for this repository.
    #[must_use]
    pub fn unexpected(&self, what: String) -> Error {
        Error::Output {
            repo: self.repo.clone(),
            what,
        }
    }

    fn failed(&self, args: &[&str], stderr: &[u8]) -> Error {
        Error::Git {
            repo: self.repo.clone(),
            command: args.first().copied().unwrap_or_default().to_owned(),
            stderr: String::from_utf8_lossy(stderr).into_owned(),
        }
    }

    fn exec(&self, args: &[&str], stdin: Option<&str>) -> Result<std::process::Output, Error> {
        Self::exec_bytes(self.command_with_args(args), stdin.map(str::as_bytes))
    }

    fn exec_bytes(
        mut command: Command,
        stdin: Option<&[u8]>,
    ) -> Result<std::process::Output, Error> {
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().map_err(|source| Error::Spawn { source })?;
        // Written from another thread: a large input and a large output would otherwise block
        // each other on the pipes.
        let writer = match (stdin, child.stdin.take()) {
            (Some(text), Some(mut pipe)) => {
                let text = text.to_owned();
                Some(std::thread::spawn(move || pipe.write_all(&text)))
            }
            _ => None,
        };
        let out = child
            .wait_with_output()
            .map_err(|source| Error::Spawn { source })?;
        if let Some(writer) = writer {
            // A failed write shows up as a failed command; its own error adds nothing.
            let _ = writer.join();
        }
        Ok(out)
    }
}

/// What can go wrong running git.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// `git` could not be started (it is not on `PATH`, for example).
    Spawn {
        /// Why the process did not start.
        source: std::io::Error,
    },
    /// A `git` command failed.
    Git {
        /// The repository it ran in.
        repo: PathBuf,
        /// The git subcommand.
        command: String,
        /// What it printed on standard error.
        stderr: String,
    },
    /// A `git` command printed something the caller does not understand.
    Output {
        /// The repository it ran in.
        repo: PathBuf,
        /// What was not understood.
        what: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { source } => write!(f, "cannot run git: {source}"),
            Self::Git {
                repo,
                command,
                stderr,
            } => write!(
                f,
                "{}: git {command} failed: {}",
                repo.display(),
                stderr.trim()
            ),
            Self::Output { repo, what } => {
                write!(f, "{}: unexpected git output: {what}", repo.display())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source } => Some(source),
            _ => None,
        }
    }
}
