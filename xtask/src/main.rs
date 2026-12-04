//! Repository tasks for bosun (#12). Run as `cargo xtask <task>`.
#![allow(
    clippy::disallowed_methods,
    reason = "a developer tool, never a child of the daemon"
)]

mod api;
#[cfg(all(test, windows))]
mod board_smoke;
mod deps;
mod fixtures;
mod mutants;
mod paired_run;
mod sqlx;
mod test_setup;
mod tool_output_fixture;
mod unsafe_code;
mod web;
#[cfg(all(test, windows))]
mod windows_upgrade_readiness;

use std::process::ExitCode;

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  check-deps          check the workspace dependency rules and that unsafe is denied outside
                      bosun-proc (#12)
  gen-api [--check]   write schema/bosun-api.schema.json from bosun-api, or check that it
                      is current (#12, #24)
  lint-fixtures [DIR] check that every id and path in fixtures/ (or DIR) is synthetic (#16)
  mutants [--shard K/N] [--platform-only] [NAME...]
                      run the mutants registered in xtask/mutants/<issue>.toml (or the named
                      ones): each one's tests must build, and its check must be green without
                      it and red with it
  mutants --list [NAME...]
                      print the registry (or the named entries), one line an entry: name,
                      issue, package, platform or -, the check (tab-separated); builds and
                      runs nothing
  mutants --warm-cache
                      measure baseline and mutant checks offline in a disposable shared target
                      (docs/warm-mutant-cache.md)
  paired-run <repeat|trial> BASELINE COMPARISON
                      compare two sanitized JSON captures offline (docs/paired-run.md)
  paired-run preset-trial STUDY
                      compare a preset candidate with two matched baselines offline
  paired-run export MANIFEST SUMMARIES <baseline-1|baseline-2|candidate|preset-study>
                      validate normalized local summaries and export a paired-run input
  sqlx-prepare [--check]
                      regenerate the sqlx offline cache `.sqlx/` against a database built by
                      the store's migrations, or check that it is current (#19)
  test-setup <helpers|daemon>
                      nextest's setup scripts: build the binaries a set of tests runs, once
                      per run, and export their paths through $NEXTEST_ENV
  tool-output-fixture <compare|check|verdict>
                      exercise the paired tool-output fixture (docs/paired-run.md)
  web [--gen-wire]    install the frozen web dependencies, check the wire types, test and build
                      the shell, or regenerate the committed TypeScript wire types";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("check-deps") => deps::run(),
        Some("gen-api") => api::run(&args[1..]),
        Some("lint-fixtures") => fixtures::run(&args[1..]),
        Some("mutants") => mutants::run(&args[1..]),
        Some("paired-run") => paired_run::run(&args[1..]),
        Some("sqlx-prepare") => sqlx::run(&args[1..]),
        Some("test-setup") => test_setup::run(&args[1..]),
        Some("tool-output-fixture") => match tool_output_fixture::run(&args[1..]) {
            Ok(status) => return ExitCode::from(status),
            Err(error) => Err(error),
        },
        Some("web") => web::run(&args[1..]),
        Some("help" | "-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}
