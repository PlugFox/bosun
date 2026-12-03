//! Run the Windows board smoke fixtures under the mutation runner.

use std::process::Command;

#[test]
fn smoke_fixtures_reject_the_stub_and_mismatched_cards() {
    // Use the system Windows PowerShell so the mutation check needs no extra installation.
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
    let output = command.output().expect("run the board smoke fixtures");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
