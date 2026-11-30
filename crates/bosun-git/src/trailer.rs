//! The `Item:`, `Run:` and `Session:` trailers (D6 of #7, #59): a hook injected into the
//! agent's git adds them, and every commit is verified against the attempt's values. Nothing is
//! ever amended.
//!
//! # The injection
//!
//! [`Hooks::install`] writes a hooks directory the daemon owns, outside every repository. Only
//! the agent's git is pointed at it, through command-scope configuration in the environment
//! (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`: `core.hooksPath`), which
//! git reads after the system, global, local and worktree files, so it overrides a
//! repository-local `core.hooksPath` (confirmed with Git for Windows by
//! `tests::the_injected_hooks_path_overrides_a_repository_local_one`). Nothing is installed in
//! `.git/hooks`, so the user's own commits never see it.
//!
//! - `prepare-commit-msg` adds the three trailers from [`ITEM_VAR`], [`RUN_VAR`] and
//!   [`SESSION_VAR`], only when [`MARKER_VAR`] is set and the commit is made in the item's own
//!   checkout (`git rev-parse --show-toplevel` equals [`CHECKOUT_VAR`]; unset or empty matches
//!   nothing), with `git interpret-trailers --if-exists replace`, so `--amend` leaves one of each.
//!   Git runs it under `--no-verify` too. A commit the agent makes in another repository (a test's
//!   throwaway one, say) inherits the environment but gets no trailer (#134).
//! - Every hook, `prepare-commit-msg` included, then runs the repository's own hook of the same
//!   name, from the `core.hooksPath` the repository's configuration sets (any scope but the
//!   command scope the injection itself is in), or from `.git/hooks`: the user's hooks keep
//!   working in agent sessions.
//!
//! # The fast path
//!
//! The lookup of the repository's own hook costs about 8 process starts per hook (two git, awk,
//! subshells), and one `git commit` runs 9 hooks. On Windows a process start through MSYS `sh`
//! is slow and does not get faster with parallel sessions, so the lookup was most of a scene's
//! session (#270, measured in `bosund`'s `executor/tests/profile.rs`). So the daemon resolves
//! the item's checkout's own hooks directory once per session ([`Hooks::locate`], in the same
//! `rev-parse` that reads the top level, so no extra git) and passes it in [`OWN_HOOKS_VAR`]. A
//! hook that runs in the item's checkout and finds no file of its name there exits without
//! starting a process. "Runs in the item's checkout" is `[ . -ef "$BOSUN_CHECKOUT" ]`: git runs a
//! hook in the work tree's root, and `-ef` compares the directory itself, so MSYS's `/d/...`
//! or `/tmp/...` spelling of the working directory does not have to match git's `D:/...`.
//! Everything else takes the full lookup: an own hook exists, another repository, the variable
//! is unset. The full lookup also keeps the check that the own directory is not the injected
//! one.
//!
//! The directory is resolved when the session starts. An edit of `core.hooksPath` during the
//! session would leave it stale, but each place that could set it is covered. The guards'
//! configuration snapshot ([`GitConfig`](crate::GitConfig), #59) covers the local and worktree
//! scopes (`.git/config`, `config.worktree`, their include targets) and refuses the attempt
//! before its verdict. It refuses a hook planted in the resolved directory too, and the fast
//! path still chains to that hook because it tests for the file on every run. The global scope
//! is the identity bundle's own file (`GIT_CONFIG_GLOBAL`), and the system scope is off
//! (`GIT_CONFIG_NOSYSTEM`).
//!
//! The entries go after the ones the identity's environment already sets (its
//! `credential.helper` reset is entry 0): [`Hooks::git_config`] is data, and `bosun-identity`'s
//! `Env::add_git_config` appends it and raises the count.
//!
//! # Verification
//!
//! An agent can bypass the hook (`-c core.hooksPath=...`, `commit-tree`). A trailer with a
//! value other than the attempt's is forged and fails the attempt ([`messages`](crate::messages)
//! with the [`Expected`] values); a missing trailer is only a line in the item report
//! ([`missing`]), since the database still links the commit by its range.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use crate::message::{self, Expected};
use crate::{Base, Error, Git};

/// The variable that switches the trailers on. Without it the injected hooks only chain.
pub const MARKER_VAR: &str = "BOSUN_TRAILERS";
/// The variable holding the `Item:` value.
pub const ITEM_VAR: &str = "BOSUN_ITEM";
/// The variable holding the `Run:` value.
pub const RUN_VAR: &str = "BOSUN_RUN";
/// The variable holding the `Session:` value.
pub const SESSION_VAR: &str = "BOSUN_SESSION";
/// The variable holding the item's checkout as `git rev-parse --show-toplevel` spells it
/// ([`Hooks::checkout`]): only a commit there gets the trailers.
pub const CHECKOUT_VAR: &str = "BOSUN_CHECKOUT";
/// The variable holding the item's checkout's own hooks directory as [`Hooks::locate`]
/// resolves it (git's spelling, as [`CHECKOUT_VAR`]). A hook that runs in the item's checkout
/// and finds no own hook of its name there exits without starting a process. When it is unset,
/// every hook does the full lookup.
pub const OWN_HOOKS_VAR: &str = "BOSUN_OWN_HOOKS";

/// The variables of the agent's environment that decide which configuration files its git
/// reads, besides the command scope: [`Hooks::locate`] uses them to resolve the own hooks.
const CONFIG_LOCATION: [&str; 5] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "HOME",
    "XDG_CONFIG_HOME",
];

/// Every hook name git runs from `core.hooksPath`; each one is installed, so each chains.
pub const HOOK_NAMES: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
];

/// The values an agent session's commits carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trailers {
    /// `Item:`, the item's reference (such as `owner/repo#59`).
    pub item: String,
    /// `Run:`, the run's id.
    pub run: String,
    /// `Session:`, the agent session's id.
    pub session: String,
}

/// The author and committer of a commit the daemon makes (E26 of #8): the repository
/// identity's, never the daemon process's global git identity.
///
/// It is set on the git command through `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`,
/// `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL`, which override every configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    /// The name.
    pub name: String,
    /// The email address.
    pub email: String,
}

impl Ident {
    /// Sets this identity as the committer of the commits `command` makes.
    pub fn committer(&self, command: &mut std::process::Command) {
        command
            .env("GIT_COMMITTER_NAME", &self.name)
            .env("GIT_COMMITTER_EMAIL", &self.email);
    }

    /// Sets this identity as the author and the committer of the commits `command` makes.
    pub fn author_and_committer(&self, command: &mut std::process::Command) {
        command
            .env("GIT_AUTHOR_NAME", &self.name)
            .env("GIT_AUTHOR_EMAIL", &self.email);
        self.committer(command);
    }
}

/// The injected hooks directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hooks {
    dir: PathBuf,
}

impl Hooks {
    /// Writes the hooks into `dir` (created if missing, every script overwritten), a directory
    /// the daemon owns outside every repository.
    ///
    /// # Errors
    ///
    /// The directory or a script cannot be written.
    pub fn install(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        for name in HOOK_NAMES {
            let path = dir.join(name);
            std::fs::write(&path, script(name))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        Ok(Self { dir })
    }

    /// The directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The command-scope configuration entries to append to the agent's
    /// `GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>` list: `core.hooksPath` = the directory, with
    /// `/` separators (git's own spelling on Windows too).
    #[must_use]
    pub fn git_config(&self) -> Vec<(String, String)> {
        vec![(
            "core.hooksPath".to_owned(),
            self.dir.to_string_lossy().replace('\\', "/"),
        )]
    }

    /// The item's checkout as the hook compares it: `git rev-parse --show-toplevel` in `git`'s
    /// repository, so both sides have git's own spelling (`D:/...` on Windows).
    ///
    /// # Errors
    ///
    /// The git command fails or prints nothing.
    pub fn checkout(git: &Git) -> Result<String, Error> {
        let top = git.run(&["rev-parse", "--show-toplevel"], None)?;
        let top = top.trim_end_matches(['\r', '\n']);
        if top.is_empty() {
            return Err(git.unexpected("an empty top level".to_owned()));
        }
        Ok(top.to_owned())
    }

    /// The item's checkout as the injected hooks see it, from one git command in `git`'s
    /// repository. That gives its top level (as [`Hooks::checkout`]) and its own hooks
    /// directory: where the agent's git finds the repository's own hooks, absolute, in git's
    /// spelling. That is the `core.hooksPath` of every scope but the command scope, or the
    /// common directory's `hooks`. `agent_env` is the agent's environment, so git reads the
    /// configuration files it names (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`, `HOME`, ...).
    /// The own directory is `None` when it is this injected directory itself.
    ///
    /// # Errors
    ///
    /// The git command fails or prints something unexpected.
    pub fn locate<K, V>(
        &self,
        git: &Git,
        agent_env: impl IntoIterator<Item = (K, V)>,
    ) -> Result<Located, Error>
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        let mut command = git.command_seeing_hooks_path();
        // The command scope is the injection (this process's own too, when it runs in a
        // session), never the repository's.
        command
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS");
        for (name, value) in agent_env {
            let known = CONFIG_LOCATION
                .iter()
                .any(|n| name.as_ref().eq_ignore_ascii_case(n));
            if known {
                command.env(name, value);
            }
        }
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-path",
            "hooks",
        ];
        let out = git.run_in(command, &args, None)?;
        let mut lines = out.lines().map(|l| l.trim_end_matches('\r'));
        let (Some(top), Some(own)) = (lines.next(), lines.next()) else {
            return Err(git.unexpected(format!("the top level and the hooks {out:?}")));
        };
        if top.is_empty() || own.is_empty() {
            return Err(git.unexpected(format!("the top level and the hooks {out:?}")));
        }
        let injected = match (std::fs::canonicalize(own), std::fs::canonicalize(&self.dir)) {
            (Ok(own), Ok(dir)) => own == dir,
            _ => false,
        };
        Ok(Located {
            checkout: top.to_owned(),
            own_hooks: (!injected).then(|| own.to_owned()),
        })
    }

    /// The variables the hook reads: the marker, the three values and the item's `checkout`
    /// (as [`Hooks::checkout`] returns it).
    #[must_use]
    pub fn env(trailers: &Trailers, checkout: &str) -> Vec<(String, String)> {
        vec![
            (MARKER_VAR.to_owned(), "1".to_owned()),
            (CHECKOUT_VAR.to_owned(), checkout.to_owned()),
            (ITEM_VAR.to_owned(), trailers.item.clone()),
            (RUN_VAR.to_owned(), trailers.run.clone()),
            (SESSION_VAR.to_owned(), trailers.session.clone()),
        ]
    }
}

/// The item's checkout as the injected hooks see it ([`Hooks::locate`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The top level, as [`Hooks::checkout`] returns it.
    pub checkout: String,
    /// The repository's own hooks directory ([`OWN_HOOKS_VAR`]), unless it is the injected one.
    pub own_hooks: Option<String>,
}

impl Located {
    /// [`Hooks::env`] for this checkout, and [`OWN_HOOKS_VAR`] when the own directory is known.
    #[must_use]
    pub fn env(&self, trailers: &Trailers) -> Vec<(String, String)> {
        let mut env = Hooks::env(trailers, &self.checkout);
        if let Some(own) = &self.own_hooks {
            env.push((OWN_HOOKS_VAR.to_owned(), own.clone()));
        }
        env
    }
}

/// The script of hook `name`: POSIX `sh`, which Git for Windows runs hooks with too.
fn script(name: &str) -> String {
    let fast = if bosun_mutant::mutant!("mutant_git_hook_looks_up_own_hooks") {
        // Mutant (`mutant_git_hook_looks_up_own_hooks`): every hook takes the full lookup.
        String::new()
    } else {
        format!(
            r#"
# In the item's checkout its own hooks directory is known (#270): without an own hook of this
# name there is nothing to chain to, and no process is started to find that out.
if [ -n "${{{OWN_HOOKS_VAR}:-}}" ] && [ -n "${{{CHECKOUT_VAR}:-}}" ] &&
    [ . -ef "${CHECKOUT_VAR}" ] && [ ! -e "${OWN_HOOKS_VAR}/$hook" ]; then
    exit 0
fi"#
        )
    };
    let marker = if bosun_mutant::mutant!("mutant_git_trailer_all_commits") {
        // Mutant: the trailers go on every commit through these hooks, marker or not.
        "true".to_owned()
    } else {
        format!("[ -n \"${{{MARKER_VAR}:-}}\" ]")
    };
    let checkout = if bosun_mutant::mutant!("mutant_git_trailers_everywhere") {
        // Mutant (`mutant_git_trailers_everywhere`): every repository is the item's checkout.
        "true".to_owned()
    } else {
        format!(
            "[ -n \"${{{CHECKOUT_VAR}:-}}\" ] && \
             [ \"$(git rev-parse --show-toplevel 2>/dev/null)\" = \"${CHECKOUT_VAR}\" ]"
        )
    };
    let trailers = if name == "prepare-commit-msg" {
        format!(
            r#"
# The trailers (D6 of #7): only in an agent session and in the item's own checkout (#134),
# replacing a previous value so that `--amend` keeps one of each.
add() {{
    [ -n "$2" ] || return 0
    git -c trailer.separators=: interpret-trailers --in-place --where end \
        --if-exists replace --if-missing add --trailer "$1: $2" "$msg" || exit 1
}}
if {marker} && [ -n "${{1:-}}" ] && {checkout}; then
    msg=$1
    add Item "${{{ITEM_VAR}:-}}"
    add Run "${{{RUN_VAR}:-}}"
    add Session "${{{SESSION_VAR}:-}}"
fi
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"#!/bin/sh
# Written by bosun (#59) into a directory outside every repository and reached only by an agent
# session's git, through GIT_CONFIG_COUNT (core.hooksPath). Do not edit: it is rewritten.
hook={name}
{trailers}
# Chain to the repository's own hook of this name: the core.hooksPath its configuration sets
# (the command scope is this injection), or the hooks directory of the repository.{fast}
own=$(git config --show-scope --get-all core.hooksPath 2>/dev/null |
    awk -F '\t' '$1 != "command" {{ v = substr($0, length($1) + 2) }} END {{ print v }}')
case $own in
    '') own=$(git rev-parse --git-common-dir)/hooks ;;
    '~/'*) own=$HOME/${{own#'~/'}} ;;
esac
case $0 in
    */*) here=${{0%/*}} ;;
    *) here=. ;;
esac
here=$(cd "$here" && pwd -P)
there=$(cd "$own" 2>/dev/null && pwd -P)
if [ -n "$there" ] && [ "$here" != "$there" ] && [ -f "$own/$hook" ] && [ -x "$own/$hook" ]; then
    exec "$own/$hook" "$@"
fi
exit 0
"#
    )
}

/// One commit since the base that lacks some of the trailers, for the item report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The commit.
    pub sha: String,
    /// The trailers it lacks: `Item`, `Run` and `Session`, in that order.
    pub keys: Vec<&'static str>,
}

/// The commits since the base (`base..HEAD`) that do not carry an `Item:`, `Run:` and
/// `Session:` trailer with an expected value (`trailer_missing` in the report). A trailer with
/// an unexpected value is forged, which [`messages`](crate::messages) reports.
///
/// # Errors
///
/// A git command fails or prints something unexpected.
pub fn missing(git: &Git, base: &Base, expected: &Expected) -> Result<Vec<Missing>, Error> {
    let mut found = Vec::new();
    for (sha, body) in crate::precondition::log(git, base)? {
        let present = message::trailers(&body);
        let keys: Vec<&'static str> = [
            ("Item", &expected.item),
            ("Run", &expected.run),
            ("Session", &expected.session),
        ]
        .into_iter()
        .filter(|(key, values)| {
            !present
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case(key) && values.contains(v))
        })
        .map(|(key, _)| key)
        .collect();
        if !keys.is_empty() {
            found.push(Missing { sha, keys });
        }
    }
    Ok(found)
}
