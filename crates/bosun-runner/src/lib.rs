//! The runners (#7, #52, #58): the runner trait, the provider runners as modules behind
//! features (Claude first), the prompt builder and the verdict executor ([`verdict`]).
//!
//! A [`Runner`] turns a [`SessionContext`] into a [`Spawn`]
//! (argv, environment additions, working directory, standard input), reads the session id and
//! the live tail from the child's standard output line by line, and classifies the exit from
//! the process status and the last lines of that output ([`Tail`]). `bosund` does the spawning
//! through `bosun-proc` (#50) and owns the bookkeeping. The verdict executor is the one part
//! that spawns, through a `bosun-proc` [`bosun_proc::Spawner`] the caller passes in.
//!
//! Of the workspace crates this one may reach `bosun-proc` only, never `bosun-store` (#12).
//!
//! # What the classification trusts
//!
//! The exit classes are those of #7 and #10: [`Exit::Ok`], [`Exit::Question`], [`Exit::Limit`]
//! (a window limit), [`Exit::Overloaded`] and [`Exit::RateLimited`] (short, retried soon, never
//! a window limit), [`Exit::Auth`], [`Exit::Crash`]. A runner never reads [`Exit::Question`] from output:
//! a question is the transition a blocking `ask_question` call of `bosun-mcp` records, and
//! nothing the agent writes in its messages ("I am done", "QUESTION: ...") changes the class
//! (invariant 2 of #1). Usage is never read from the stream either: the transcript ingested by
//! stage 0 is the single source of the bill.
#![cfg_attr(
    test,
    allow(clippy::disallowed_methods, reason = "a test's own children")
)]

#[cfg(feature = "claude")]
pub mod claude;
#[cfg(feature = "codex")]
pub mod codex;
pub mod prompt;
pub mod verdict;

#[cfg(all(test, feature = "claude", feature = "codex"))]
mod launch_context;

use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::path::PathBuf;
use std::time::SystemTime;

/// A session id: a UUID in its canonical lowercase text form.
///
/// The daemon assigns it before spawn and persists it with the attempt, so a crash right after
/// spawn still knows which session to resume.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

/// The text given to [`SessionId::parse`] is not a UUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAUuid(pub String);

impl fmt::Display for NotAUuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a UUID", self.0)
    }
}

impl std::error::Error for NotAUuid {}

impl SessionId {
    /// Parses the 8-4-4-4-12 hexadecimal form, either case; stores it lowercase.
    ///
    /// # Errors
    ///
    /// [`NotAUuid`] when the text has another shape.
    pub fn parse(text: &str) -> Result<Self, NotAUuid> {
        let groups: Vec<&str> = text.split('-').collect();
        let shaped = groups.len() == 5
            && groups
                .iter()
                .zip([8, 4, 4, 4, 12])
                .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()));
        if shaped {
            Ok(Self(text.to_ascii_lowercase()))
        } else {
            Err(NotAUuid(text.to_owned()))
        }
    }

    /// A version 4 UUID from 16 random bytes the caller draws (this crate has no random
    /// source): the version and variant bits are set, the other 122 bits are the input's.
    #[must_use]
    pub fn from_random_bytes(mut bytes: [u8; 16]) -> Self {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex = bytes.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        Self(format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        ))
    }

    /// The canonical text form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What to spawn: the program, its arguments, the environment additions, the working directory
/// and the bytes for standard input.
///
/// The environment here is only what the runner adds; the base environment is the agent
/// environment of #54, built from an allowlist by `bosund`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    /// The program, as resolved by the caller.
    pub program: PathBuf,
    /// The arguments, without the program.
    pub args: Vec<OsString>,
    /// Variables added to the agent environment.
    pub env: Vec<(OsString, OsString)>,
    /// The working directory.
    pub cwd: PathBuf,
    /// Written to the child's standard input, which is then closed. The prompt goes here rather
    /// than in argv: it can exceed the Windows command-line limit (32 767 characters).
    pub stdin: Option<String>,
    /// Why the command must not be started at all, decided by the runner while building it (a
    /// system prompt file it cannot read, #311). The caller then starts nothing and ends the
    /// session as [`Exit::Crash`] with this reason; the rest of the command is not meant to run.
    pub refusal: Option<String>,
}

/// The tool permissions of a session, from the repository's permission policy (#7).
///
/// The lists are passed to the agent CLI; they are not the enforcement. The post-hoc checks of
/// the verdict and the credential-free agent environment (#54) are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPolicy {
    /// Tool rules the session may use without asking, in the provider's rule syntax.
    pub allow: Vec<String>,
    /// Tool rules the session may never use.
    pub deny: Vec<String>,
    /// Whether `git push` is allowed. Off by default: push is denied (#7).
    pub allow_push: bool,
    /// Repository-relative, `/`-separated paths the session may not edit: the repository's
    /// protected paths less the card's `allow-protected` (#7). A runner turns them into deny
    /// rules; the guard before the verdict is the enforcement.
    pub protected: Vec<String>,
}

impl Default for ToolPolicy {
    /// The built-in tools that read, search and edit the working tree, and the shells; push
    /// denied.
    fn default() -> Self {
        Self {
            allow: [
                "Read",
                "Glob",
                "Grep",
                "Edit",
                "Write",
                "NotebookEdit",
                "Bash",
                "PowerShell",
            ]
            .map(str::to_owned)
            .to_vec(),
            deny: Vec::new(),
            allow_push: false,
            protected: Vec::new(),
        }
    }
}

/// An MCP server of a session, in the provider's server configuration syntax (for Claude Code,
/// the value of one entry of `mcpServers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    /// The server's name; its tools are `mcp__<name>__<tool>`.
    pub name: String,
    /// The server's configuration as JSON text, such as
    /// `{"command": "bosun-mcp", "args": ["--item", "..."]}`.
    pub config: String,
}

/// Everything a runner needs to build the command of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// The working directory: the repository's checkout.
    pub cwd: PathBuf,
    /// Absolute directories outside the working tree that the session's tools must be able
    /// to write. Codex widens its write sandbox by exactly these directories. Claude has no
    /// write sandbox and ignores them.
    pub writable_dirs: Vec<PathBuf>,
    /// The pre-assigned session id.
    pub session_id: SessionId,
    /// The user prompt ([`prompt::Prompt::user`]), sent on standard input.
    pub prompt: String,
    /// A daemon explanation to prepend to a resume prompt, including its trailing blank line.
    pub resume_note: Option<String>,
    /// The file holding [`prompt::Prompt::system`], which the daemon writes before spawn.
    pub system_prompt_file: PathBuf,
    /// The per-session MCP configuration file, which the daemon writes before spawn (for
    /// Claude, from [`claude::mcp_config`]).
    pub mcp_config_file: PathBuf,
    /// The per-session settings file the daemon writes before spawn (for Claude, from
    /// [`claude::session_settings`]).
    pub settings_file: PathBuf,
    /// The names of the servers in that file other than `bosun`: the repository's
    /// `repo.<name>.mcp_servers` (#4). Their tools are pre-allowed.
    pub repo_mcp_servers: Vec<String>,
    /// The tool permissions.
    pub policy: ToolPolicy,
    /// The model, when the repository names one; otherwise the CLI's default.
    pub model: Option<String>,
    /// The effort level (`--effort`), when the card or the repository names one (one of
    /// `bosun_core::EFFORT_LEVELS`); otherwise the CLI's default.
    pub effort: Option<String>,
}

/// How the child process ended, as the spawner saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessExit {
    /// The exit code; `None` when the process was ended by a signal or killed without one.
    pub code: Option<i32>,
}

/// The class of a session's end (#7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// The session ended normally; the daemon runs the verdict.
    Ok,
    /// The agent asked a blocking question. Never returned by [`Runner::classify_exit`]: it is
    /// the transition `ask_question` records, never something read from output.
    Question,
    /// A window limit: the account's usage window is spent; park until `reset` (or a default
    /// backoff when `None`), then resume.
    Limit {
        /// When the limit resets, if the output said.
        reset: Option<SystemTime>,
        /// The window the provider named, verbatim (`five_hour`, `seven_day`, or whatever else
        /// it writes); `None` when it named none (the legacy text).
        window: Option<String>,
    },
    /// The provider is overloaded (status 529): retried after a short backoff, never a window
    /// limit.
    Overloaded,
    /// A short, 429-class rate limit with no window named: retried after a short backoff,
    /// never a window limit.
    RateLimited,
    /// Authentication failed or expired: Needs you, retrying cannot help.
    Auth,
    /// Anything else.
    Crash {
        /// What was seen, for the attempt record.
        reason: String,
    },
}

/// The last lines of a session's standard output, bounded.
#[derive(Debug, Clone)]
pub struct Tail {
    lines: VecDeque<String>,
    cap: usize,
}

impl Tail {
    /// The default bound: the end of a session (a limit or error event, the result) is a few
    /// lines, so this keeps far more than classification reads.
    pub const DEFAULT_LINES: usize = 256;

    /// An empty tail that keeps the last `cap` lines (at least one).
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    /// Appends one line of output (without its line break), dropping the oldest beyond the
    /// bound.
    pub fn push(&mut self, line: impl Into<String>) {
        if self.lines.len() == self.cap {
            self.lines.pop_front();
        }
        self.lines.push_back(line.into());
    }

    /// A tail of the lines of `text`, with [`Tail::DEFAULT_LINES`].
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut tail = Self::new(Self::DEFAULT_LINES);
        for line in text.lines() {
            tail.push(line);
        }
        tail
    }

    /// The kept lines, oldest first.
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }
}

impl Default for Tail {
    fn default() -> Self {
        Self::new(Self::DEFAULT_LINES)
    }
}

/// One entry of the live tail (#4: the Session view and the live-tail event), parsed from a line
/// of output. Tool calls are collapsed to their names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEntry {
    /// The session started.
    Started {
        /// The model the CLI reports.
        model: Option<String>,
    },
    /// Text the agent wrote.
    Text(String),
    /// A tool call.
    Tool {
        /// The tool's name.
        name: String,
    },
    /// A tool call the CLI refused under the permission lists.
    Denied {
        /// The tool's name.
        tool: String,
    },
    /// An error the provider reported.
    Error(String),
    /// The session's end, as the CLI reported it.
    Ended {
        /// Whether the CLI reported an error.
        is_error: bool,
    },
}

/// A tool call the agent CLI refused under the permission lists (#7: refusals per attempt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// The tool's name (`Bash`, `Edit`, `mcp__docs__search`).
    pub tool: String,
    /// The call's subject (a command line, a path, a URL), capped at [`Denial::TARGET_CAP`]
    /// characters; `None` when the stream did not say.
    pub target: Option<String>,
    /// Why the CLI refused it (for Claude Code, the event's `decision_reason_type`, such as
    /// `rule`), when the stream still says.
    pub reason: Option<String>,
}

impl Denial {
    /// The longest target kept, in characters.
    pub const TARGET_CAP: usize = 500;
}

/// What one line of output says about the session's background tasks (#201): commands,
/// subagents and watches the agent started to run on while its turn ends. A runner maps its
/// provider's events to these ([`Runner::background`]); [`BackgroundTasks`] counts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundEvent {
    /// A background task started, or a foreground task moved to the background; its id.
    Started(String),
    /// A background task ended.
    Ended {
        /// The task's id.
        id: String,
        /// Whether it was stopped (killed) rather than completing or failing on its own.
        stopped: bool,
    },
    /// The full set of live background tasks, by id, replacing any set counted before.
    Live(Vec<String>),
    /// The main conversation took a turn (not a subagent's turn).
    Turn,
}

/// The background tasks of a session left out at its exit, counted from the
/// [`BackgroundEvent`]s of every line of its output (#201).
///
/// Ids are task ids, kept in two sets, `live` and `stopped`:
///
/// - [`BackgroundEvent::Started`] inserts the id into `live`;
/// - [`BackgroundEvent::Ended`] removes it from `live`, and when `stopped`, inserts it into
///   `stopped`;
/// - [`BackgroundEvent::Live`] replaces `live` with its ids (a missed event is corrected);
/// - [`BackgroundEvent::Turn`] clears `stopped`;
/// - [`BackgroundTasks::out`] is `live` plus `stopped`.
///
/// So a task is out at exit when it is still live at the end of the stream, or when it was
/// stopped after the main conversation's last turn: the CLI ended it at its ceiling or at exit,
/// with no turn left to handle it. A task the agent stopped itself is followed by the agent's
/// next turn, and is not counted.
#[derive(Debug, Default, Clone)]
pub struct BackgroundTasks {
    live: BTreeSet<String>,
    stopped: BTreeSet<String>,
}

impl BackgroundTasks {
    /// Counts the events of one line (or of several), in order.
    pub fn observe(&mut self, events: impl IntoIterator<Item = BackgroundEvent>) {
        for event in events {
            match event {
                BackgroundEvent::Started(id) => {
                    self.live.insert(id);
                }
                BackgroundEvent::Ended { id, stopped } => {
                    self.live.remove(&id);
                    if stopped {
                        self.stopped.insert(id);
                    }
                }
                BackgroundEvent::Live(ids) => self.live = ids.into_iter().collect(),
                BackgroundEvent::Turn => self.stopped.clear(),
            }
        }
    }

    /// The tasks out so far: live, or stopped since the main conversation's last turn.
    #[must_use]
    pub fn out(&self) -> u32 {
        u32::try_from(self.live.len().saturating_add(self.stopped.len())).unwrap_or(u32::MAX)
    }
}

/// A coding-agent CLI driven unattended (#7).
pub trait Runner {
    /// Whether the CLI takes the daemon's id for a new session (#299). `true` (Claude,
    /// `--session-id`): the provider's id is [`SessionContext::session_id`], and a resume names
    /// it. `false` (Codex, whose CLI assigns its own thread id): [`SessionContext::session_id`]
    /// is bosun's id only (the session's directory, credential, tail and `Session:` trailer);
    /// the provider's id is the one [`Runner::session_id`] reads from the output, which the
    /// daemon persists when first reported and passes to [`Runner::resume_command`].
    fn assigns_session_id(&self) -> bool;

    /// The command of a new session under the daemon's [`SessionContext::session_id`] (which
    /// the CLI takes only when [`Runner::assigns_session_id`]).
    fn command(&self, ctx: &SessionContext) -> Spawn;

    /// The session id one line of output reports, if it reports one. The daemon persists it as
    /// soon as it is known; for a runner that pre-assigns ids it confirms the assignment.
    fn session_id(&self, line: &str) -> Option<SessionId>;

    /// The live-tail entries of one line of output, in order; none for a line that carries
    /// nothing to show.
    fn live_entries(&self, line: &str) -> Vec<LiveEntry>;

    /// Shell commands named by this stdout line, in the order the provider reports them.
    fn commands(&self, _line: &str) -> Vec<String> {
        Vec::new()
    }

    /// Whether the daemon should judge commands with the repository's configured guard.
    fn wants_command_guard(&self) -> bool {
        false
    }

    /// What one line of output says about the session's background tasks (#201); none for a
    /// line that says nothing. Read from every line, as [`Runner::live_entries`] is: a task
    /// started early in a long session has left the [`Tail`] by its end.
    fn background(&self, line: &str) -> Vec<BackgroundEvent>;

    /// The class of the session's end. Never [`Exit::Question`].
    fn classify_exit(&self, exit: ProcessExit, tail: &Tail) -> Exit;

    /// The tool calls the CLI refused during the session, in the order the stream lists them,
    /// read from the session's tail; none when the tail says nothing about refusals.
    fn denials(&self, tail: &Tail) -> Vec<Denial>;

    /// The command that resumes session `id` (after a limit, a sleep, a crash): the provider's
    /// id, which is bosun's when [`Runner::assigns_session_id`], else the one the session
    /// reported.
    fn resume_command(&self, id: &SessionId, ctx: &SessionContext) -> Spawn;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_id_parses_and_normalises() {
        let id = SessionId::parse("00000000-0000-4000-8000-0000000000AB").unwrap();
        assert_eq!(id.as_str(), "00000000-0000-4000-8000-0000000000ab");
        for bad in [
            "",
            "00000000-0000-4000-8000",
            "00000000-0000-4000-8000-00000000000g",
            "000000000-000-4000-8000-000000000000",
        ] {
            assert!(SessionId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_random_session_id_is_version_4() {
        let id = SessionId::from_random_bytes([0xff; 16]);
        assert_eq!(id.as_str(), "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert_eq!(SessionId::parse(id.as_str()).unwrap(), id);
    }

    #[test]
    fn the_tail_keeps_the_last_lines() {
        let mut tail = Tail::new(2);
        for line in ["a", "b", "c"] {
            tail.push(line);
        }
        assert_eq!(tail.lines().collect::<Vec<_>>(), ["b", "c"]);
    }

    #[test]
    fn no_background_task_is_out_by_default() {
        assert_eq!(BackgroundTasks::default().out(), 0);
    }

    #[test]
    fn the_live_set_replaces_what_the_starts_added() {
        let mut tasks = BackgroundTasks::default();
        tasks.observe([
            BackgroundEvent::Started("a".to_owned()),
            BackgroundEvent::Started("b".to_owned()),
        ]);
        assert_eq!(tasks.out(), 2);
        // The end of `a` was missed; the live set corrects it.
        tasks.observe([BackgroundEvent::Live(vec!["b".to_owned()])]);
        assert_eq!(tasks.out(), 1);
        tasks.observe([BackgroundEvent::Ended {
            id: "b".to_owned(),
            stopped: false,
        }]);
        assert_eq!(tasks.out(), 0);
    }

    #[test]
    fn a_stopped_task_counts_until_the_next_turn() {
        let mut tasks = BackgroundTasks::default();
        tasks.observe([
            BackgroundEvent::Started("a".to_owned()),
            BackgroundEvent::Ended {
                id: "a".to_owned(),
                stopped: true,
            },
        ]);
        assert_eq!(tasks.out(), 1);
        tasks.observe([BackgroundEvent::Turn]);
        assert_eq!(tasks.out(), 0);
    }
}
