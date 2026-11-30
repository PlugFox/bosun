//! The scene's binaries and paths: the helpers built once per run, the scene's endpoint.

use std::sync::OnceLock;

use super::super::*;

/// Removes from `command` every variable it would inherit from a bosun session (#134): each
/// `BOSUN_*` and the command-scope configuration (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_*`,
/// `GIT_CONFIG_VALUE_*`) that points git at the session's hooks, so a scene's git behaves the
/// same inside a session and outside one. (`bosun-git`'s tests have their own copy.)
pub(crate) fn without_session(command: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("BOSUN_")
            || text == "GIT_CONFIG_COUNT"
            || text.starts_with("GIT_CONFIG_KEY_")
            || text.starts_with("GIT_CONFIG_VALUE_")
        {
            command.env_remove(&name);
        }
    }
    command
}

/// Writes `text` to `path` as an executable script (mode 0755 on Unix).
///
/// On Unix the file is written by a child `sh`, never through a descriptor of this process:
/// the tests run on many threads, and a child forked by another test while this process held
/// the file open for writing keeps that descriptor until its own `exec`, so executing the
/// script meanwhile fails with `ETXTBSY` ("Text file busy").
pub(crate) fn write_executable(path: &Path, text: &str) {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        let mut child = Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success(), "writing {}: {status}", path.display());
    }
    #[cfg(not(unix))]
    std::fs::write(path, text).unwrap();
}

/// How long a session that asked a blocking question may go on in these scenarios.
pub(crate) const GRACE: Duration = Duration::from_secs(2);

/// The login every identity check sees, and the viewer of the fake GitHub.
pub(crate) const LOGIN: &str = "synthetic-login";

/// The repository whose issues are the cards of the fake Projects v2 board.
pub(crate) const BOARD_REPO: &str = "synthetic-owner/demo";

/// The binaries the scenes run, built next to this test binary.
pub(crate) struct Built {
    pub(crate) agent: PathBuf,
    pub(crate) mcp: PathBuf,
    /// The session shim (#8), which worktree-mode sessions run a copy of.
    pub(crate) shim: PathBuf,
}

/// Runs `cargo build` with `args` and returns the executables of `names`, wherever the target
/// and build directories are.
pub(crate) fn cargo_build(args: &[&str], names: &[&str]) -> Vec<PathBuf> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut build = Command::new(cargo);
    build
        .args(["build", "--locked"])
        .args(args)
        .arg("--message-format=json")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(std::process::Stdio::inherit());
    if !cfg!(debug_assertions) {
        build.arg("--release");
    }
    let out = build.output().unwrap();
    assert!(out.status.success(), "building {names:?} failed");
    let messages = String::from_utf8_lossy(&out.stdout);
    names
        .iter()
        .map(|name| {
            messages
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|m| m["target"]["name"] == *name)
                .find_map(|m| m["executable"].as_str().map(PathBuf::from))
                .unwrap_or_else(|| panic!("cargo names the {name} executable"))
        })
        .collect()
}

/// `fake-agent`, `bosun-mcp` and `bosun-shim`, built once.
pub(crate) fn built() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| {
        // A child test process (#68) is handed what its parent built.
        if let (Some(agent), Some(mcp), Some(shim)) = (
            std::env::var_os(BUILT_AGENT_VAR),
            std::env::var_os(BUILT_MCP_VAR),
            std::env::var_os(BUILT_SHIM_VAR),
        ) {
            return Built {
                agent: PathBuf::from(agent),
                mcp: PathBuf::from(mcp),
                shim: PathBuf::from(shim),
            };
        }
        let mut both = cargo_build(
            &["--package", "fake-agent", "--package", "bosun-mcp"],
            &["fake-agent", "bosun-mcp"],
        );
        let mut shim = cargo_build(
            &["--package", "bosun-proc", "--bin", "bosun-shim"],
            &["bosun-shim"],
        );
        let (mcp, agent) = (both.remove(1), both.remove(0));
        Built {
            agent,
            mcp,
            shim: shim.remove(0),
        }
    })
}

/// The variables a child test process finds `fake-agent`, `bosun-mcp` and `bosun-shim` in.
pub(crate) const BUILT_AGENT_VAR: &str = "BOSUN_TEST_FAKE_AGENT";
pub(crate) const BUILT_MCP_VAR: &str = "BOSUN_TEST_BOSUN_MCP";
pub(crate) const BUILT_SHIM_VAR: &str = "BOSUN_TEST_BOSUN_SHIM";

pub(crate) fn fake_agent() -> &'static Path {
    &built().agent
}

pub(crate) fn bosun_mcp() -> &'static Path {
    &built().mcp
}

pub(crate) fn bosun_shim() -> &'static Path {
    &built().shim
}

/// A fresh endpoint for one scene's API.
pub(crate) fn scene_endpoint(dir: &Path) -> bosun_client::Endpoint {
    if cfg!(windows) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        bosun_client::Endpoint::new(format!(
            "bosun-test-loop-{}-{n}-{nanos}",
            std::process::id()
        ))
    } else {
        // One per process: the child daemon of the crash tests shares the scene's directory.
        bosun_client::Endpoint::new(dir.join(format!("bosund-{}.sock", std::process::id())))
    }
}

/// A path as a POSIX shell in a verdict reads it.
pub(crate) fn sh_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
