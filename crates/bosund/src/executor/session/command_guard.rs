//! The repository's optional stop of a shell command already started by a Codex session.
//! The script is trusted by the operator and read from the base commit in the daemon's clone.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bosun_config::{CommandGuard, Repo};
use bosun_git::Git;
use bosun_proc::{ChildSpec, NativeSpawner, Output, Spawner};
use bosun_runner::Runner;
use tokio::io::AsyncReadExt as _;

use super::{Claimed, Run, Shared, blocking, write_private};

const TIMEOUT: Duration = Duration::from_secs(5);
const NOTE_CAP: usize = 2_000;
const FIRST_LINE_CAP: usize = 200;
const FAILURE_LOG: &str = "command-guard-unavailable";

pub(super) struct Refusal {
    pub(super) command: String,
    stderr: String,
}

impl Refusal {
    /// Whether this refusal ends the attempt, and the reason to record.
    pub(super) async fn outcome(&self, shared: &Shared, run: &Run) -> (bool, String) {
        // Mutant (`mutant_session_guard_uncapped`): all refusals lead to resumes.
        if bosun_mutant::mutant!("mutant_session_guard_uncapped") {
            return (false, self.reason(false));
        }
        match shared.deps.reader.denials(&run.item).await {
            Ok(denials) => {
                let exhausted = denials
                    .iter()
                    .filter(|d| {
                        d.attempt == run.attempt && d.source == bosun_store::DenialSource::Hook
                    })
                    .count()
                    >= 3;
                (exhausted, self.reason(exhausted))
            }
            Err(e) => {
                let reason = format!("guard: could not read previous refusals: {e}");
                shared.trouble(format!("{}: {reason}", run.item));
                (true, reason)
            }
        }
    }

    fn reason(&self, exhausted: bool) -> String {
        let first: String = self
            .stderr
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(FIRST_LINE_CAP)
            .collect();
        if exhausted {
            format!("guard: 4 commands refused, the last: {first}")
        } else {
            format!("guard: {first}")
        }
    }

    pub(super) fn note(&self) -> String {
        let stderr = self.stderr.trim_end_matches(['\r', '\n']);
        format!(
            "The daemon stopped your command: {}\n{stderr}\n\n",
            self.command
        )
    }
}

pub(super) struct Guard {
    spec: ChildSpec,
    failure_log: PathBuf,
}

impl Guard {
    /// Prepares a fresh copy for each spawn, or recovers it from the same base when re-attached.
    /// Use the clone itself, with Git's hooks disabled and replacement objects ignored.
    pub(super) async fn prepare(
        repo: &Repo,
        claimed: &Claimed,
        runner: &impl Runner,
        dir: &Path,
        agent: (&Path, &[(OsString, OsString)]),
        run: &Run,
    ) -> Option<Self> {
        let config = repo
            .policy
            .command_guard
            .as_ref()
            .filter(|_| runner.wants_command_guard())?;
        let clone = claimed
            .worktree
            .as_ref()
            .map_or_else(|| repo.path.clone(), |wt| wt.workspace.clone_path());
        let base = claimed.base.head.clone();
        let config = config.clone();
        let failure_log = dir.join(FAILURE_LOG);
        let dir = dir.to_owned();
        let (cwd, env) = (agent.0.to_owned(), agent.1.to_vec());
        match blocking(move || Self::spec(&config, &clone, &base, &dir, cwd, env)).await {
            Ok(spec) => Some(Self { spec, failure_log }),
            Err(e) => {
                log_failure(&failure_log, run, &e);
                None
            }
        }
    }

    pub(super) async fn reattach(
        repo: &Repo,
        claimed: &Claimed,
        runner: &impl Runner,
        dir: &Path,
        record: &Path,
        run: &Run,
    ) -> Option<Self> {
        if repo.policy.command_guard.is_none() || !runner.wants_command_guard() {
            return None;
        }
        // The shim kept the original cwd and the exact agent environment, including the
        // runner's additions and the shared build directory.
        let spec = record.with_file_name(bosun_proc::shim::SPEC_FILE);
        match blocking(move || bosun_proc::shim::Spec::read(&spec)).await {
            Ok(spec) => {
                Self::prepare(repo, claimed, runner, dir, (&spec.cwd, &spec.env), run).await
            }
            Err(e) => {
                log_failure(
                    &dir.join(FAILURE_LOG),
                    run,
                    &format!("cannot restore the agent's environment: {e}"),
                );
                None
            }
        }
    }

    fn spec(
        config: &CommandGuard,
        clone: &Path,
        base: &str,
        dir: &Path,
        cwd: PathBuf,
        env: Vec<(OsString, OsString)>,
    ) -> Result<ChildSpec, String> {
        let object = format!("{base}:{}", config.file);
        let out = Git::new(clone)
            .command_with_args(&["--no-replace-objects", "cat-file", "blob", &object])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "cannot read {object}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let dir = dir.join("command-guard");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let extension = Path::new(&config.file)
            .extension()
            .and_then(OsStr::to_str)
            .filter(|ext| ext.bytes().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_default();
        let copy = std::path::absolute(dir.join("guard").with_extension(extension))
            .map_err(|e| e.to_string())?;
        write_private(&copy, &out.stdout).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if config.run[0] == "{file}" {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        // Mutant (`mutant_session_guard_from_worktree`): run the agent's editable script.
        let file = if bosun_mutant::mutant!("mutant_session_guard_from_worktree") {
            cwd.join(&config.file)
        } else {
            copy
        };
        let mut argv = config.run.iter().map(|arg| {
            if arg == "{file}" {
                file.as_os_str().to_owned()
            } else {
                OsString::from(arg)
            }
        });
        let name = argv.next().expect("validated guard argv");
        let program = executable(&name)
            .ok_or_else(|| format!("program {} is unavailable", name.display()))?;
        Ok(ChildSpec {
            program,
            args: argv.collect(),
            env,
            cwd,
            stdin: None,
        })
    }

    /// Watches only live stdout. A failing guard is logged once and allows the command.
    pub(super) async fn judge(
        &mut self,
        runner: &impl Runner,
        line: &[u8],
        run: &Run,
    ) -> Option<Refusal> {
        for command in runner.commands(String::from_utf8_lossy(line).trim_end()) {
            self.spec.stdin = Some(
                serde_json::json!({
                    "tool_name": "Bash",
                    "tool_input": { "command": command }
                })
                .to_string()
                .into_bytes(),
            );
            match self.invoke().await {
                Ok(Some(stderr)) => return Some(Refusal { command, stderr }),
                Ok(None) => {}
                Err(e) => log_failure(&self.failure_log, run, &e.to_string()),
            }
        }
        None
    }

    async fn invoke(&self) -> io::Result<Option<String>> {
        let bosun_proc::Spawned {
            mut tree,
            mut stdout,
            mut stderr,
        } = NativeSpawner.spawn(&self.spec)?;
        let result = tokio::time::timeout(TIMEOUT, async {
            let mut sink = tokio::io::sink();
            tokio::try_join!(
                tree.wait(),
                tokio::io::copy(&mut stdout, &mut sink),
                read_stderr(&mut stderr),
            )
        })
        .await;
        let _ = tree.kill_tree();
        let Ok(result) = result else {
            return Ok(None);
        };
        let (status, _, stderr) = result?;
        // Mutant (`mutant_session_guard_refusal_ignored`): exit 2 allows the command too.
        Ok((status.code() == Some(2)
            && !bosun_mutant::mutant!("mutant_session_guard_refusal_ignored"))
        .then_some(stderr))
    }
}

/// Keep the warning suppression marker with the session through re-attachment.
fn log_failure(marker: &Path, run: &Run, reason: &str) {
    match std::fs::File::create_new(marker) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        _ => crate::log::log!("bosund: {}: command guard unavailable: {reason}", run.item),
    }
}

/// Resolve the launcher before setting the child's cwd. Windows batch files would introduce
/// an implicit command shell.
fn executable(name: &OsStr) -> Option<PathBuf> {
    let path = std::env::var_os("PATH");
    let program = bosun_config::tools::find_program(name.to_str()?, path.as_deref())?;
    if cfg!(windows)
        && program
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        return None;
    }
    std::path::absolute(program).ok()
}

/// Keep enough bytes for the first `NOTE_CAP` characters, while draining the rest of the pipe.
async fn read_stderr(stderr: &mut Output) -> io::Result<String> {
    let mut prefix = Vec::new();
    stderr
        .take((4 * NOTE_CAP) as u64)
        .read_to_end(&mut prefix)
        .await?;
    tokio::io::copy(stderr, &mut tokio::io::sink()).await?;
    Ok(String::from_utf8_lossy(&prefix)
        .chars()
        .take(NOTE_CAP)
        .collect())
}
