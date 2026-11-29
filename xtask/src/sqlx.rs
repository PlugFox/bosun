//! Regenerates or checks the committed sqlx offline cache, `.sqlx/` (#12, #19).
//!
//! The query macros are checked against a scratch database that the embedded migrations of
//! `bosun-store` build from nothing, so the cache describes exactly the schema the binary
//! ships. Needs the sqlx CLI pinned in `mise.toml` (`cargo sqlx`).

use std::path::{Path, PathBuf};
use std::process::Command;

const MIGRATIONS: &str = "crates/bosun-store/migrations";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// `PATH` with the directory of mise's `cargo-sqlx` first, when mise knows one.
///
/// Outside `mise exec` only mise's shims are on `PATH`, and on Windows they are `.cmd` files,
/// which cargo does not run as a subcommand: `cargo sqlx` then fails with "no such command"
/// (a verdict runs without mise; #277's first attempt).
fn sqlx_path() -> Option<std::ffi::OsString> {
    let output = Command::new("mise")
        .args(["which", "cargo-sqlx"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let exe = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let dir = exe.parent()?.to_path_buf();
    let rest = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(dir).chain(std::env::split_paths(&rest))).ok()
}

fn cargo_sqlx(root: &Path, url: &str, args: &[&str]) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
    if let Some(path) = sqlx_path() {
        command.env("PATH", path);
    }
    let status = command
        .arg("sqlx")
        .args(args)
        .current_dir(root)
        .env("DATABASE_URL", url)
        .env("SQLX_OFFLINE", "false")
        .status()
        .map_err(|e| format!("cannot run cargo sqlx: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cargo sqlx {} failed ({status})", args.join(" ")))
    }
}

/// `sqlx-prepare [--check]`: rebuild the scratch database, then write `.sqlx/` or, with
/// `--check`, fail when it is not what the queries and migrations produce.
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err("usage: cargo xtask sqlx-prepare [--check]".to_owned()),
    };
    let root = workspace_root();
    let dir = root.join("target").join("sqlx-prepare");
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // sqlx takes everything after `sqlite:` up to `?` as the file name; forward slashes keep a
    // Windows path valid in it.
    let db = dir
        .join("prepare.db")
        .display()
        .to_string()
        .replace('\\', "/");
    let url = format!("sqlite:{db}?mode=rwc");

    cargo_sqlx(&root, &url, &["database", "setup", "--source", MIGRATIONS])?;
    let mut prepare = vec!["prepare", "--workspace"];
    if check {
        prepare.push("--check");
    }
    // Tests hold queries too.
    prepare.extend(["--", "--all-targets"]);
    cargo_sqlx(&root, &url, &prepare)
}
