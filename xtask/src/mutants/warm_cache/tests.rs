use super::*;

const GREEN: [Verdict; 2] = [Verdict::Pass, Verdict::Pass];
const FIRST_RED: [Verdict; 2] = [Verdict::Red, Verdict::Pass];
const SECOND_RED: [Verdict; 2] = [Verdict::Pass, Verdict::Red];

fn output(verdicts: [Verdict; 2], dependencies: Option<[bool; 2]>) -> RunOutput {
    let mut stdout = String::new();
    if let Some(fresh) = dependencies {
        for (name, fresh) in ["first", "second"].into_iter().zip(fresh) {
            writeln!(stdout, r#"{{"reason":"compiler-artifact","manifest_path":"{name}/Cargo.toml","fresh":{fresh}}}"#).unwrap();
        }
        // Cargo also reports the test binary, which is excluded from dependency counts.
        stdout.push_str(
            r#"{"reason":"compiler-artifact","manifest_path":"xtask/Cargo.toml","fresh":false}"#,
        );
        stdout.push('\n');
    }
    stdout.push_str("{\"reason\":\"build-finished\",\"success\":true}\n\nrunning 2 tests\n");
    let mut failed = 0;
    for (name, verdict) in TESTS.into_iter().zip(verdicts) {
        let status = match verdict {
            Verdict::Pass => "ok",
            Verdict::Red => {
                failed += 1;
                "FAILED"
            }
            Verdict::Ignored => unreachable!(),
        };
        writeln!(stdout, "test {name} ... {status}").unwrap();
    }
    let status = if failed == 0 { "ok" } else { "FAILED" };
    writeln!(stdout, "test result: {status}. {} passed; {failed} failed; 0 ignored; 0 measured; 20 filtered out; finished in 0.00s", 2 - failed).unwrap();
    RunOutput {
        exit: Some(if failed == 0 { 0 } else { 101 }),
        stdout: stdout.into_bytes(),
    }
}

fn scenario(outputs: [RunOutput; 4]) -> (String, bool) {
    let scratch = tempfile::tempdir().unwrap();
    let root = super::super::workspace_root();
    let target = scratch.path().join(super::super::SHARED);
    let mut scripted = outputs
        .into_iter()
        .zip([None, Some(MUTANTS[0]), Some(MUTANTS[1]), None]);
    // Include gaps between invocations. Only the time spent inside each is reported.
    let mut ticks = [0, 1200, 1300, 1550, 1600, 1920, 2000, 2210].into_iter();
    let measured = measure(
        &root,
        scratch.path(),
        |command| {
            let (run, expected_switch) = scripted.next().unwrap();
            assert_eq!(command.get_current_dir(), Some(root.as_path()));
            assert_eq!(
                command
                    .get_envs()
                    .find(|(key, _)| *key == "CARGO_TARGET_DIR")
                    .unwrap()
                    .1,
                Some(target.as_os_str()),
            );
            let switches: Vec<_> = command
                .get_envs()
                .filter_map(|(key, value)| {
                    value
                        .filter(|_| key.to_string_lossy().starts_with(bosun_mutant::PREFIX))
                        .map(|value| (key.to_string_lossy().into_owned(), value))
                })
                .collect();
            let expected: Vec<_> = expected_switch
                .into_iter()
                .map(|name| (super::super::switch(name), std::ffi::OsStr::new("1")))
                .collect();
            assert_eq!(switches, expected);
            assert!(command.get_args().any(|arg| arg == "--offline"));
            assert!(command.get_args().any(|arg| arg == "--exact"));
            assert!(
                TESTS
                    .iter()
                    .all(|test| command.get_args().any(|arg| arg == *test))
            );
            Ok(run)
        },
        || Duration::from_millis(ticks.next().unwrap()),
    )
    .unwrap();
    assert!(scripted.next().is_none());
    assert!(ticks.next().is_none());
    summarize(&measured)
}

#[test]
fn warm_mutant_cache_reports_the_cold_and_warm_evidence() {
    let (summary, valid) = scenario([
        output(GREEN, Some([false, false])),
        output(FIRST_RED, Some([true, true])),
        output(SECOND_RED, Some([true, false])),
        output(GREEN, None),
    ]);
    assert!(valid, "{summary}");
    assert_eq!(
        summary,
        include_str!("../../../fixtures/warm-mutant-cache/expected.txt").replace("\r\n", "\n")
    );
}

#[test]
fn warm_mutant_cache_rejects_stale_results() {
    let (summary, valid) = scenario([
        output(GREEN, None),
        output(FIRST_RED, None),
        // Cargo returned a red exit and the right totals, but ran the previous mutant's binary.
        output(FIRST_RED, None),
        output(GREEN, None),
    ]);
    assert!(!valid, "{summary}");
    assert!(summary.contains("rejected: named checks did not produce the planned verdicts"));
    assert!(!summary.contains("Verified"));

    let (summary, valid) = scenario([
        output(GREEN, None),
        output(FIRST_RED, None),
        output(SECOND_RED, None),
        output(SECOND_RED, None),
    ]);
    assert!(!valid, "{summary}");
    assert!(summary.contains("warm baseline | 210 ms | exit 101 | 2 selected (1 passed, 1 failed"));
    assert!(!summary.contains("Verified"));
}

#[test]
fn warm_mutant_cache_rejects_unobserved_verdicts() {
    let (summary, valid) = scenario([
        output(GREEN, None),
        output(FIRST_RED, None),
        output(SECOND_RED, None),
        RunOutput {
            exit: Some(0),
            stdout: b"running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 22 filtered out; finished in 0.00s\n".to_vec(),
        },
    ]);
    assert!(!valid, "{summary}");
    assert!(summary.contains("0 selected (0 passed, 0 failed, 0 ignored)"));
    assert!(!summary.contains("Verified"));

    let (summary, valid) = scenario([
        output(GREEN, None),
        output(FIRST_RED, None),
        RunOutput {
            exit: Some(101),
            stdout: Vec::new(),
        },
        output(GREEN, None),
    ]);
    assert!(!valid, "{summary}");
    assert!(summary.contains("test counts unavailable"));
    assert!(!summary.contains("Verified"));
}

#[test]
fn warm_mutant_cache_keeps_manifest_mutants_in_their_own_target() {
    let scratch = tempfile::tempdir().unwrap();
    let root = super::super::workspace_root();
    let manifest = "mutant_core_async_runtime";
    let command =
        super::super::command_in(&root, scratch.path(), manifest, true, &["test"]).unwrap();
    let target = scratch.path().join(manifest);
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "CARGO_TARGET_DIR" && value == Some(target.as_os_str()))
    );
    assert!(command.get_envs().any(|(key, value)| {
        key == "RUSTFLAGS"
            && value
                .unwrap()
                .to_string_lossy()
                .ends_with(r#"--cfg manifest_mutant="mutant_core_async_runtime""#)
    }));
}
