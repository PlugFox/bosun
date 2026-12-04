//! An offline measurement of two workspace-only switches in one disposable target.

use std::fmt::Write as _;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

const MUTANTS: [&str; 2] = [
    "mutant_expand_warm_reuses_wrong_result",
    "mutant_expand_warm_counts_unobserved_verdict",
];
const TESTS: [&str; 2] = [
    "mutants::warm_cache::tests::warm_mutant_cache_rejects_stale_results",
    "mutants::warm_cache::tests::warm_mutant_cache_rejects_unobserved_verdicts",
];
const BUILDS: [Build; 4] = [Build::Cold, Build::Mutant(0), Build::Mutant(1), Build::Warm];
const MAX_STDOUT: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Build {
    Cold,
    Mutant(usize),
    Warm,
}

impl Build {
    fn name(self) -> &'static str {
        match self {
            Self::Cold | Self::Warm => "baseline",
            Self::Mutant(index) => MUTANTS[index],
        }
    }

    fn command(self, root: &Path, scratch: &Path) -> Result<Command, String> {
        let (name, mutated) = match self {
            Self::Mutant(index) => (MUTANTS[index], true),
            Self::Cold | Self::Warm => (MUTANTS[0], false),
        };
        // A JSON-quoted path is also a TOML basic string, including on Windows.
        let build_dir = serde_json::to_string(&scratch.join("build"))
            .map_err(|e| format!("cannot encode the disposable build path: {e}"))?;
        let build_config = format!("build.build-dir={build_dir}");
        super::command_in(
            root,
            scratch,
            name,
            mutated,
            &[
                "test",
                "--offline",
                "--locked",
                "--quiet",
                "--package",
                "xtask",
                "--bin",
                "xtask",
                "--message-format=json",
                "--config",
                &build_config,
                "--",
                "--exact",
                "--format=pretty",
                "--color=never",
                TESTS[0],
                TESTS[1],
            ],
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Red,
    Ignored,
}

impl Verdict {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Red => "red",
            Self::Ignored => "ignored",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TestCounts {
    passed: u32,
    failed: u32,
    ignored: u32,
}

impl TestCounts {
    fn parse(line: &str) -> Option<(bool, Self)> {
        let (status, rest) = line.split_once(". ")?;
        let green = match status {
            "ok" => true,
            "FAILED" => false,
            _ => return None,
        };
        let mut fields = rest.split("; ");
        let passed = fields.next()?.strip_suffix(" passed")?.parse().ok()?;
        let failed = fields.next()?.strip_suffix(" failed")?.parse().ok()?;
        let ignored = fields.next()?.strip_suffix(" ignored")?.parse().ok()?;
        (fields.next()? == "0 measured").then_some((
            green,
            Self {
                passed,
                failed,
                ignored,
            },
        ))
    }
}

#[derive(Debug, Default)]
struct Dependencies {
    reused: u32,
    recompiled: u32,
}

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum CargoMessage {
    CompilerArtifact {
        manifest_path: PathBuf,
        fresh: bool,
    },
    BuildFinished {
        success: bool,
    },
    #[serde(other)]
    Other,
}

struct RunOutput {
    exit: Option<i32>,
    stdout: Vec<u8>,
}

#[derive(Default)]
struct Evidence {
    checks: [Option<Verdict>; 2],
    tests: Option<(bool, TestCounts)>,
    dependencies: Option<Dependencies>,
    build_failed: bool,
    malformed: bool,
}

impl Evidence {
    fn parse(stdout: &[u8]) -> Self {
        let mut evidence = Self::default();
        for line in String::from_utf8_lossy(stdout).lines() {
            if let Some(summary) = line.strip_prefix("test result: ") {
                let counts = TestCounts::parse(summary);
                evidence.malformed |= evidence.tests.is_some() || counts.is_none();
                evidence.tests = counts;
            } else if let Some((name, status)) = line
                .strip_prefix("test ")
                .and_then(|line| line.rsplit_once(" ... "))
            {
                let verdict = match status {
                    "ok" => Verdict::Pass,
                    "FAILED" => Verdict::Red,
                    "ignored" => Verdict::Ignored,
                    _ => continue,
                };
                if let Some(index) = TESTS.iter().position(|test| *test == name) {
                    evidence.malformed |= evidence.checks[index].replace(verdict).is_some();
                } else {
                    evidence.malformed = true;
                }
            } else if line.starts_with('{') {
                match serde_json::from_str(line) {
                    Ok(CargoMessage::CompilerArtifact {
                        manifest_path,
                        fresh,
                    }) if !manifest_path.ends_with("xtask/Cargo.toml") => {
                        let counts = evidence
                            .dependencies
                            .get_or_insert_with(Dependencies::default);
                        if fresh {
                            counts.reused += 1;
                        } else {
                            counts.recompiled += 1;
                        }
                    }
                    Ok(CargoMessage::BuildFinished { success }) => {
                        evidence.build_failed |= !success;
                    }
                    _ => {}
                }
            }
        }
        evidence
    }

    fn verify(&self, build: Build, exit: Option<i32>) -> Result<(), &'static str> {
        let mut expected = [Some(Verdict::Pass); 2];
        let failed = if let Build::Mutant(index) = build {
            expected[index] = Some(Verdict::Red);
            1
        } else {
            0
        };
        let green = failed == 0;
        if self.build_failed || self.malformed || exit != Some(if green { 0 } else { 101 }) {
            return Err("unexpected Cargo exit or malformed test evidence");
        }
        if bosun_mutant::mutant!("mutant_expand_warm_counts_unobserved_verdict")
            && self.checks == [None; 2]
        {
            // Mutant (`mutant_expand_warm_counts_unobserved_verdict`): infer the expected
            // verdict from the exit code even though neither named test was observed.
            return Ok(());
        }
        let counts = TestCounts {
            passed: 2 - failed,
            failed,
            ignored: 0,
        };
        if self.tests.as_ref() != Some(&(green, counts)) {
            return Err("expected two selected tests with the planned pass and fail counts");
        }
        // Mutant (`mutant_expand_warm_reuses_wrong_result`): treat the previous mutant's red
        // verdict as evidence for the current mutant, without checking which test went red.
        let reuse_red = bosun_mutant::mutant!("mutant_expand_warm_reuses_wrong_result") && !green;
        if !reuse_red && self.checks != expected {
            return Err("named checks did not produce the planned verdicts");
        }
        Ok(())
    }
}

struct Measurement {
    build: Build,
    elapsed: Duration,
    exit: Option<i32>,
    evidence: Evidence,
}

fn measure(
    root: &Path,
    scratch: &Path,
    mut invoke: impl FnMut(Command) -> Result<RunOutput, String>,
    mut now: impl FnMut() -> Duration,
) -> Result<Vec<Measurement>, String> {
    BUILDS
        .into_iter()
        .map(|build| {
            let command = build.command(root, scratch)?;
            let started = now();
            let output = invoke(command)?;
            let elapsed = now()
                .checked_sub(started)
                .ok_or("the measurement clock moved backwards")?;
            Ok(Measurement {
                build,
                elapsed,
                exit: output.exit,
                evidence: Evidence::parse(&output.stdout),
            })
        })
        .collect()
}

fn summarize(measurements: &[Measurement]) -> (String, bool) {
    let mut summary = String::new();
    let mut valid = true;
    for step in measurements {
        let phase = if matches!(step.build, Build::Cold) {
            "cold"
        } else {
            "warm"
        };
        let exit = step
            .exit
            .map_or_else(|| "unavailable".to_owned(), |code| code.to_string());
        let _ = write!(
            summary,
            "{phase} {} | {} ms | exit {exit}",
            step.build.name(),
            step.elapsed.as_millis()
        );
        if let Some((_, counts)) = &step.evidence.tests {
            let _ = write!(
                summary,
                " | {} selected ({} passed, {} failed, {} ignored)",
                u64::from(counts.passed) + u64::from(counts.failed) + u64::from(counts.ignored),
                counts.passed,
                counts.failed,
                counts.ignored
            );
        } else {
            summary.push_str(" | test counts unavailable");
        }
        if let Some(counts) = &step.evidence.dependencies {
            let _ = writeln!(
                summary,
                " | dependencies: {} reused, {} recompiled",
                counts.reused, counts.recompiled
            );
        } else {
            summary.push_str(" | dependency evidence unavailable\n");
        }
        for (test, verdict) in TESTS.into_iter().zip(step.evidence.checks) {
            let _ = writeln!(
                summary,
                "  {test}: {}",
                verdict.map_or("unobserved", Verdict::label)
            );
        }
        if let Err(reason) = step.evidence.verify(step.build, step.exit) {
            let _ = writeln!(summary, "  rejected: {reason}");
            valid = false;
        }
    }
    if valid {
        summary.push_str("Verified both green baselines and both named mutant failures.\n");
    }
    (summary, valid)
}

fn invoke(mut command: Command) -> Result<RunOutput, String> {
    let run = (|| -> io::Result<_> {
        let mut child = command.stdout(Stdio::piped()).spawn()?;
        let mut pipe = child.stdout.take().expect("Cargo stdout is piped");
        let mut stdout = Vec::new();
        let read = pipe.by_ref().take(MAX_STDOUT + 1).read_to_end(&mut stdout);
        if stdout.len() as u64 > MAX_STDOUT {
            // Drain the pipe before waiting, so Cargo can finish even after reaching the cap.
            let _ = io::copy(&mut pipe, &mut io::sink());
        }
        drop(pipe);
        let exit = child.wait()?.code();
        read?;
        Ok(RunOutput { exit, stdout })
    })()
    .map_err(|e| format!("cannot measure Cargo: {e}"))?;
    if run.stdout.len() as u64 > MAX_STDOUT {
        return Err("Cargo output exceeded the warm-cache evidence limit".to_owned());
    }
    Ok(run)
}

pub(super) fn run() -> Result<(), String> {
    let root = super::workspace_root();
    if MUTANTS.iter().any(|name| super::in_manifest(&root, name)) {
        return Err("warm-cache measurements require workspace-only mutants".to_owned());
    }
    let scratch = tempfile::Builder::new()
        .prefix("bosun-warm-mutant-")
        .tempdir()
        .map_err(|e| format!("cannot create a disposable build root: {e}"))?;
    let start = Instant::now();
    let measurements = measure(&root, scratch.path(), invoke, || start.elapsed())?;
    let (summary, valid) = summarize(&measurements);
    print!("{summary}");
    if valid {
        Ok(())
    } else {
        Err("warm-cache measurement did not verify every named check".to_owned())
    }
}

#[cfg(test)]
mod tests;
