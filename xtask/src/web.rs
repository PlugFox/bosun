//! Check, test and build the web package inside this worktree's target directory.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::mutants::workspace_root;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let generate = match args {
        [] => false,
        [flag] if flag == "--gen-wire" => true,
        _ => return Err("usage: cargo xtask web [--gen-wire]".to_owned()),
    };
    let root = workspace_root();
    let source = root.join("web");
    let stage = root.join("target/web");
    stage_file(&source, &stage, "package.json")?;
    stage_file(&source, &stage, "package-lock.json")?;
    stage_file(&source, &stage, "generate-wire.mjs")?;
    npm(
        &stage,
        &source,
        &[
            "ci",
            "--include=dev",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
    )?;
    if generate {
        return npm(&stage, &source, &["run", "wire:generate"]);
    }
    npm(&stage, &source, &["run", "wire:check"])?;
    for name in [
        "index.html",
        "tsconfig.json",
        "vite.config.ts",
        "src/analytics-charts.tsx",
        "src/board-drag.ts",
        "src/board-read.ts",
        "src/board.tsx",
        "src/dashboard.css",
        "src/dashboard.tsx",
        "src/dialog.tsx",
        "src/drag.ts",
        "src/fallback-order.tsx",
        "src/kanban.css",
        "src/main.tsx",
        "src/model-defaults.tsx",
        "src/notifications.tsx",
        "src/progress.tsx",
        "src/repo-policy.tsx",
        "src/repositories.tsx",
        "src/routes.ts",
        "src/rpc.ts",
        "src/style.css",
        "src/wire.ts",
        "tests/board.test.tsx",
        "tests/dashboard.test.tsx",
        "tests/kanban.test.tsx",
    ] {
        stage_file(&source, &stage, name)?;
    }
    npm(&stage, &source, &["run", "type-check"])?;
    npm(&stage, &source, &["test"])?;
    npm(&stage, &source, &["run", "build"])?;
    println!("Web assets in {}", stage.join("dist").display());
    Ok(())
}

fn stage_file(source: &Path, stage: &Path, name: &str) -> Result<(), String> {
    let dest = stage.join(name);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let from = source.join(name);
    fs::copy(&from, &dest).map_err(|e| format!("{} to {}: {e}", from.display(), dest.display()))?;
    Ok(())
}

fn npm(stage: &Path, source: &Path, args: &[&str]) -> Result<(), String> {
    let program = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let status = Command::new(program)
        .args(args)
        .current_dir(stage)
        .env("BOSUN_WEB_SOURCE", source)
        .env("NPM_CONFIG_CACHE", stage.join("npm-cache"))
        .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
        .status()
        .map_err(|e| format!("{program}: {e}; see the web build instructions in README.md"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("npm {}: {status}", args.join(" ")))
    }
}
