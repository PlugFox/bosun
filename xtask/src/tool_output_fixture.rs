//! Deterministic tool responses for a settings repair, with a shared semantic verdict.

use std::fs;
use std::io::{self, Write};

use serde_json::{Value, json};

const BEFORE: &str = include_str!("../fixtures/tool-output/before.txt");
const AFTER: &str = include_str!("../fixtures/tool-output/after.txt");
const STREAM_LIMIT: usize = 1024;
const SETTINGS_MISMATCH: u8 = 3;

#[derive(Clone, Copy)]
enum Arm {
    Verbose,
    Compact,
}

struct Capture {
    status: u8,
    stdout: String,
    stderr: String,
}

fn verdict(source: &str) -> u8 {
    if source.lines().eq(["workers=4", "mode=safe"]) {
        0
    } else {
        SETTINGS_MISMATCH
    }
}

fn tail(text: &str) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(STREAM_LIMIT))..]
}

impl Capture {
    fn check(source: &str) -> Self {
        let status = verdict(source);
        let mut stdout = "Fixture worker: dry-run capacity probe completed.\n".repeat(32);
        let mut stderr = "Fixture progress: checked local probe metadata.\n".repeat(32);
        if status == 0 {
            stdout.push_str("Settings match: workers=4 and mode=safe.\n");
        } else {
            stdout.push_str("Settings mismatch: expected workers=4 and mode=safe.\n");
            stderr.push_str("Configuration rejected: settings validation failed.\n");
        }
        Self {
            status,
            stdout,
            stderr,
        }
    }

    fn response(&self, arm: Arm) -> (&str, &str) {
        if matches!(arm, Arm::Compact) {
            if self.status == 0 {
                return ("Settings check passed (exit 0).\n", "");
            }
            // Mutant (`mutant_next_context_arm_discards_failure_evidence`): keep the exit code
            // while substituting a generic failure summary for both diagnostic streams.
            if bosun_mutant::mutant!("mutant_next_context_arm_discards_failure_evidence") {
                return ("Settings check failed.\n", "");
            }
        }
        (tail(&self.stdout), tail(&self.stderr))
    }
}

fn comparison() -> Value {
    let cases = [("before", BEFORE), ("after", AFTER)].map(|(phase, source)| {
        let capture = Capture::check(source);
        let count = |arm| {
            let (stdout, stderr) = capture.response(arm);
            json!({
                "status": capture.status,
                "stdout_bytes": stdout.len(),
                "stderr_bytes": stderr.len(),
                "response_bytes": stdout.len() + stderr.len(),
                "context_bytes": source.len() + stdout.len() + stderr.len(),
            })
        };
        json!({
            "phase": phase,
            "source_bytes": source.len(),
            "captured_stdout_bytes": capture.stdout.len(),
            "captured_stderr_bytes": capture.stderr.len(),
            "verbose": count(Arm::Verbose),
            "compact": count(Arm::Compact),
        })
    });
    json!({
        "card": "repair-worker-settings",
        "shape": "settings-repair-v1",
        "variable": "tool-output",
        "effort": "high",
        "byte_counts": "exact",
        "stream_limit_bytes": STREAM_LIMIT,
        "cases": cases,
        "provider_eqv": null,
        "provider_accuracy": null,
    })
}

pub(super) fn run(args: &[String]) -> Result<u8, String> {
    let usage = "usage: cargo xtask tool-output-fixture <compare|check <verbose|compact> FILE|verdict FILE>";
    match args {
        [command] if command == "compare" => {
            let report = serde_json::to_string_pretty(&comparison()).map_err(|e| e.to_string())?;
            println!("{report}");
            Ok(0)
        }
        [command, arm, path] if command == "check" => {
            let arm = match arm.as_str() {
                "verbose" => Arm::Verbose,
                "compact" => Arm::Compact,
                _ => return Err(usage.into()),
            };
            let capture = Capture::check(&read_source(path)?);
            let (stdout, stderr) = capture.response(arm);
            io::stdout()
                .write_all(stdout.as_bytes())
                .and_then(|()| io::stderr().write_all(stderr.as_bytes()))
                .map_err(|e| format!("could not write fixture response: {e}"))?;
            Ok(capture.status)
        }
        [command, path] if command == "verdict" => {
            let status = verdict(&read_source(path)?);
            if status == 0 {
                println!("pass");
            } else {
                println!("fail: expected workers=4 and mode=safe");
            }
            Ok(status)
        }
        _ => Err(usage.into()),
    }
}

fn read_source(path: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("could not read fixture source {path}: {e}"))
}
