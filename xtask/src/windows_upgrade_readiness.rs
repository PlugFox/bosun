//! Drive the packaged Windows preflight with temporary fixtures and a stubbed Windows inspector.

use std::process::Command;

#[test]
fn windows_upgrade_readiness_distinguishes_idle_task_and_listener_states() {
    check(
        "safe idle|Windows inspector|package-only CLI|incompatible migrations",
        None,
    );
}

#[test]
fn windows_upgrade_readiness_refuses_active_and_ready_work() {
    // Mutant (`mutant_more_upgrade_preflight_misses_active_work`) reaches the offline fixture.
    let mutant = bosun_mutant::mutant!("mutant_more_upgrade_preflight_misses_active_work")
        .then_some("MissActiveWork");
    check("rejects active and Ready work", mutant);
}

#[test]
fn windows_upgrade_readiness_requires_the_exact_package_shim() {
    // Mutant (`mutant_more_upgrade_preflight_accepts_mismatched_shim`) reaches the offline fixture.
    let mutant = bosun_mutant::mutant!("mutant_more_upgrade_preflight_accepts_mismatched_shim")
        .then_some("AcceptMismatchedShim");
    check("rejects mismatched or missing package shim", mutant);
}

fn check(pattern: &str, mutant: Option<&str>) {
    let mut command = Command::new("node.exe");
    command
        .current_dir(crate::mutants::workspace_root())
        .args(["--test", "--test-name-pattern", pattern])
        .arg("scripts/windows-upgrade-readiness.test.mjs")
        .env_remove("BOSUN_UPGRADE_FIXTURE_MUTANT");
    if let Some(value) = mutant {
        command.env("BOSUN_UPGRADE_FIXTURE_MUTANT", value);
    }
    let output = command
        .output()
        .expect("run Windows upgrade preflight fixtures");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
