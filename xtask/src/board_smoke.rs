//! Run the Windows board smoke fixtures under the mutation runner.

use std::process::Command;

fn fixture_command() -> Command {
    // Use system Windows PowerShell so the mutation check needs no extra installation.
    let mut command = Command::new("powershell.exe");
    command.current_dir(crate::mutants::workspace_root()).args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        "scripts/board-smoke.ps1",
        "-SelfTest",
    ]);
    command
}

fn assert_fixture(mut command: Command) {
    let output = command.output().expect("run the board smoke fixtures");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn smoke_fixtures_reject_the_stub_and_mismatched_cards() {
    let mut command = fixture_command();
    // The PowerShell switches are accepted only by -SelfTest.
    if bosun_mutant::mutant!("mutant_board_smoke_accepts_empty_shell") {
        command.args(["-FixtureMutant", "AcceptEmptyShell"]);
    } else if bosun_mutant::mutant!("mutant_board_smoke_skips_board_comparison") {
        command.args(["-FixtureMutant", "SkipBoardComparison"]);
    } else if bosun_mutant::mutant!("mutant_run_board_smoke_skips_mcp_card") {
        command.args(["-FixtureMutant", "SkipMcpCard"]);
    } else if bosun_mutant::mutant!("mutant_follow_smoke_skips_bot_reply_assertion") {
        command.args(["-FixtureMutant", "SkipBotReply"]);
    } else if bosun_mutant::mutant!("mutant_next_packaged_smoke_skips_exact_batch_assertion") {
        command.args(["-FixtureMutant", "SkipExactBatchAssertion"]);
    }
    assert_fixture(command);
}

#[test]
fn next_release_smoke_rejects_missing_named_tests() {
    let mut command = fixture_command();
    command.args(["-FixtureCase", "TestSelection"]);
    if bosun_mutant::mutant!("mutant_next_gate_accepts_zero_tests") {
        command.args(["-FixtureMutant", "AcceptZeroTests"]);
    }
    assert_fixture(command);
}

#[test]
fn next_release_smoke_requires_a_paused_first_tick() {
    let mut command = fixture_command();
    command.args(["-FixtureCase", "Restart"]);
    if bosun_mutant::mutant!("mutant_next_gate_omits_pause_after_restart") {
        command.args(["-FixtureMutant", "OmitPauseAfterRestart"]);
    }
    assert_fixture(command);
}
