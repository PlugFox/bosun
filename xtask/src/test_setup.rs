//! `cargo xtask test-setup <helpers|daemon>`: the nextest setup scripts of
//! `.config/nextest.toml`. Each builds the binaries a set of tests runs, once per run, and hands
//! their paths to every test process through the file `$NEXTEST_ENV` names. `cargo test` does
//! not run them: there the tests build the binaries themselves, with the same packages.
//!
//! They were shell scripts, and nextest runs a setup command without a shell: from PowerShell
//! on Windows `sh` is not on PATH (Git Bash puts it there), and the setup failed before any test.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let lines = match args {
        [which] if which == "helpers" => helpers()?,
        [which] if which == "daemon" => daemon()?,
        _ => return Err("usage: cargo xtask test-setup <helpers|daemon>".to_owned()),
    };
    let env = std::env::var_os("NEXTEST_ENV")
        .ok_or("NEXTEST_ENV is not set: run under `cargo nextest run`")?;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&env)
        .map_err(|e| format!("{}: {e}", Path::new(&env).display()))?;
    for line in lines {
        writeln!(file, "{line}").map_err(|e| format!("NEXTEST_ENV: {e}"))?;
    }
    Ok(())
}

/// `fake-agent`, `bosun-mcp` and `bosun-shim` for the bosund scenes: the same two builds as
/// `built()` in `crates/bosund/src/executor/tests.rs`, so both resolve the same features and
/// share one cache. Always a debug build, and `built()` takes the exported paths first: a
/// `--cargo-profile release` run uses these debug helpers too.
fn helpers() -> Result<Vec<String>, String> {
    let mut built = build(&["--package", "fake-agent", "--package", "bosun-mcp"])?;
    built.extend(build(&["--package", "bosun-proc", "--bin", "bosun-shim"])?);
    let mut lines = Vec::new();
    for (name, var) in [
        ("fake-agent", "BOSUN_TEST_FAKE_AGENT"),
        ("bosun-mcp", "BOSUN_TEST_BOSUN_MCP"),
        ("bosun-shim", "BOSUN_TEST_BOSUN_SHIM"),
    ] {
        let path = executable(&built, name)?;
        lines.push(format!("{var}={}", path.display()));
    }
    Ok(lines)
}

/// `bosund`, `bosun-mcp`, `fake-agent` and `recount` for `bosun-cli`'s `tests/cli.rs` and
/// `tests/loop_commands.rs`, whose `bin_dir()` builds the same packages: their directory.
///
/// Without it each test process ran this build itself. Its packages unify features apart from
/// the workspace build nextest made, so the first test recompiled `sqlx` and `bosund` inside
/// its own 240 s limit and timed out on CI's Windows runner.
fn daemon() -> Result<Vec<String>, String> {
    let built = build(&[
        "--package",
        "bosund",
        "--package",
        "bosun-mcp",
        "--package",
        "fake-agent",
        "--package",
        "recount",
    ])?;
    let path = executable(&built, "bosund")?;
    let dir = path
        .parent()
        .ok_or_else(|| format!("{}: no directory", path.display()))?;
    Ok(vec![format!("BOSUN_TEST_BIN_DIR={}", dir.display())])
}

/// Runs `cargo build --locked` with `args`; returns each built executable's target name and path.
fn build(args: &[&str]) -> Result<Vec<(String, PathBuf)>, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(&cargo)
        .args(["build", "--locked", "--message-format=json"])
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("{cargo}: {e}"))?;
    if !output.status.success() {
        return Err(format!("cargo build {}: {}", args.join(" "), output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|message| {
            let name = message["target"]["name"].as_str()?.to_owned();
            let path = message["executable"].as_str()?;
            Some((name, PathBuf::from(path)))
        })
        .collect())
}

/// The path of the executable target `name` among `built`.
fn executable(built: &[(String, PathBuf)], name: &str) -> Result<PathBuf, String> {
    built
        .iter()
        .rev()
        .find(|(target, _)| target == name)
        .map(|(_, path)| path.clone())
        .ok_or_else(|| format!("test-setup: cargo named no {name} executable"))
}
