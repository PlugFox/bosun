//! Exercise the same fixture commands the operator can use in a disposable trial.

use std::process::{Command, Output};

use serde_json::Value;

const BEFORE: &[u8] = include_bytes!("../fixtures/tool-output/before.txt");
const AFTER: &[u8] = include_bytes!("../fixtures/tool-output/after.txt");

#[allow(
    clippy::disallowed_methods,
    reason = "the test starts the local xtask binary"
)]
fn fixture(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(dir.path())
        .arg("tool-output-fixture")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn compact_arm_preserves_failure_evidence() {
    let dir = tempfile::tempdir().unwrap();
    for (source, status, verdict_line) in [
        (BEFORE, 3, "fail: expected workers=4 and mode=safe\n"),
        (AFTER, 0, "pass\n"),
        (
            b"workers=4\nmode=unsafe\n",
            3,
            "fail: expected workers=4 and mode=safe\n",
        ),
    ] {
        std::fs::write(dir.path().join("settings.txt"), source).unwrap();
        let verdict = fixture(&dir, &["verdict", "settings.txt"]);
        assert_eq!(verdict.status.code(), Some(status));
        assert_eq!(verdict.stdout, verdict_line.as_bytes());
        let verbose = fixture(&dir, &["check", "verbose", "settings.txt"]);
        let compact = fixture(&dir, &["check", "compact", "settings.txt"]);
        assert_eq!(verbose.status, verdict.status);
        assert_eq!(compact.status, verdict.status);
        if status == 0 {
            assert!(
                verbose
                    .stdout
                    .ends_with(b"Settings match: workers=4 and mode=safe.\n")
            );
            assert_eq!(compact.stdout, b"Settings check passed (exit 0).\n");
            assert_eq!(compact.stderr, b"");
            assert!(verbose.stdout.len() + verbose.stderr.len() > compact.stdout.len());
        } else {
            assert!(
                verbose
                    .stdout
                    .ends_with(b"Settings mismatch: expected workers=4 and mode=safe.\n")
            );
            assert!(
                verbose
                    .stderr
                    .ends_with(b"Configuration rejected: settings validation failed.\n")
            );
            assert!(
                compact.stdout == verbose.stdout,
                "compact check changed stdout failure evidence"
            );
            assert!(
                compact.stderr == verbose.stderr,
                "compact check changed stderr failure evidence"
            );
        }
    }
}

#[test]
fn tool_output_fixture_counts_the_actual_response_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let report = fixture(&dir, &["compare"]);
    assert!(report.status.success(), "{:?}", report.stderr);
    let counts: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(counts["effort"], "high");
    assert_eq!(counts["byte_counts"], "exact");
    assert_eq!(counts.get("provider_eqv"), Some(&Value::Null));
    assert_eq!(counts.get("provider_accuracy"), Some(&Value::Null));
    assert_eq!(counts["stream_limit_bytes"], 1024);
    let cases = counts["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for (case, source) in cases.iter().zip([BEFORE, AFTER]) {
        std::fs::write(dir.path().join("settings.txt"), source).unwrap();
        assert_eq!(case["source_bytes"], source.len());
        for arm in ["verbose", "compact"] {
            let result = fixture(&dir, &["check", arm, "settings.txt"]);
            let response = &case[arm];
            let response_bytes = result.stdout.len() + result.stderr.len();
            assert_eq!(
                response["status"].as_i64(),
                result.status.code().map(i64::from)
            );
            assert_eq!(response["stdout_bytes"], result.stdout.len());
            assert_eq!(response["stderr_bytes"], result.stderr.len());
            assert_eq!(response["response_bytes"], response_bytes);
            assert_eq!(response["context_bytes"], source.len() + response_bytes);
            for (kept, raw) in [
                (result.stdout.len(), "captured_stdout_bytes"),
                (result.stderr.len(), "captured_stderr_bytes"),
            ] {
                assert!(kept <= 1024);
                assert!(case[raw].as_u64().unwrap() > 1024);
                if arm == "verbose" || case["phase"] == "before" {
                    assert_eq!(kept, 1024);
                }
            }
        }
    }
}
