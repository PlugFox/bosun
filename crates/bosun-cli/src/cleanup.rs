//! Preview and explicit selection of one workspace cleanup candidate.

use std::fmt::Write as _;

use bosun_api::{
    CleanupApplyOutcome, CleanupApplyParams, CleanupInventory, CleanupParams, CleanupReason,
    CleanupRefusal, method,
};
use clap::Args;

use crate::{Failure, Global, Section, connect, exit, identities, output};

#[derive(Debug, Args)]
pub(crate) struct CleanupArgs {
    /// Limit the inventory to this configured repository.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    /// Select one candidate ID from the inventory.
    #[arg(long, value_name = "ID", requires = "repo")]
    candidate: Option<String>,
    /// Confirm removal of the selected candidate, subject to a fresh daemon check.
    #[arg(long, requires = "candidate")]
    apply: bool,
}

pub(crate) async fn run(global: &Global, args: &CleanupArgs) -> Result<String, Failure> {
    let names = identities(global, args.repo.as_deref())?;
    let [identity] = names.as_slice() else {
        return Err(Failure::new(
            exit::USAGE,
            "cleanup requires one identity; pass --identity or --repo",
        ));
    };
    let mut client = connect(global).await?;
    if let (Some(repo), Some(candidate_id)) = (&args.repo, &args.candidate) {
        let outcome = client
            .call::<method::CleanupApply>(&CleanupApplyParams {
                identity: identity.clone(),
                repo: repo.clone(),
                candidate_id: candidate_id.clone(),
                confirm: args.apply,
            })
            .await?;
        return Ok(output(
            global,
            vec![Section::of(identity, &outcome, |outcome, out| {
                render_outcome(*outcome, out);
            })?],
        ));
    }
    let inventory = client
        .call::<method::CleanupInventory>(&CleanupParams {
            identity: identity.clone(),
            repo: args.repo.clone(),
        })
        .await?;
    let section = Section::of(&inventory.identity, &inventory, render)?;
    Ok(output(global, vec![section]))
}

fn reason_text(reason: CleanupReason) -> &'static str {
    match reason {
        CleanupReason::CleanMerged => "clean checkout, commits reachable from target",
        CleanupReason::StaleAdmin => "stale Git admin entry",
        CleanupReason::EmptyQuarantine => "empty quarantined directory",
        CleanupReason::Active => "active worktree",
        CleanupReason::Retained => "retained worktree or registered process",
        CleanupReason::Leased => "item holds or awaits a lease",
        CleanupReason::Dirty => "local changes or extra files",
        CleanupReason::Unmerged => "commits outside target history",
        CleanupReason::OutsideRoot => "path escapes the workspace boundary",
        CleanupReason::Unresolved => "ownership or safety could not be verified",
    }
}

fn render_outcome(outcome: CleanupApplyOutcome, out: &mut String) {
    match outcome {
        CleanupApplyOutcome::Removed { recorded: true } => {
            let _ = writeln!(out, "Removed one empty workspace directory.");
        }
        CleanupApplyOutcome::Removed { recorded: false } => {
            let _ = writeln!(
                out,
                "Removed one empty workspace directory. The ledger update failed."
            );
        }
        CleanupApplyOutcome::Refused { reason } => {
            let reason = match reason {
                CleanupRefusal::ConfirmationRequired => "pass --apply to confirm removal",
                CleanupRefusal::CandidateChanged => "candidate is unknown or changed since preview",
                CleanupRefusal::Protected { reason } => reason_text(reason),
                CleanupRefusal::UnsupportedPlatform => {
                    "safe removal is unavailable on this platform"
                }
                CleanupRefusal::Unavailable => "safety checks or directory removal failed",
            };
            let _ = writeln!(out, "Cleanup refused ({reason}).");
        }
    }
}

fn render(inventory: &CleanupInventory, out: &mut String) {
    let _ = writeln!(out, "{} workspace cleanup (dry run)", inventory.identity);
    if inventory.entries.is_empty() {
        let _ = writeln!(out, "  No workspace leftovers found.");
    }
    for entry in &inventory.entries {
        let status = if entry.protected {
            "protected"
        } else {
            "candidate"
        };
        let reason = reason_text(entry.reason);
        let age = entry.age_ms.map_or_else(
            || "unknown age".to_owned(),
            |ms| format!("{} s old", ms / 1_000),
        );
        let _ = write!(
            out,
            "  {}  {}  {status} ({reason}, {age}",
            entry.repo, entry.path
        );
        if let Some(bytes) = entry.bytes {
            let _ = write!(out, ", {bytes} bytes recorded");
        }
        let _ = write!(out, ")");
        if let Some(id) = &entry.candidate_id {
            let _ = write!(out, "  ID {id}");
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use bosun_api::{CleanupEntry, CleanupKind};
    use clap::Parser as _;

    use super::*;
    use crate::{Cli, Command};

    #[test]
    fn cleanup_accepts_a_repo_and_identity() {
        let cli = Cli::try_parse_from(["bosun", "cleanup", "--repo", "demo", "--identity", "test"])
            .unwrap();
        assert_eq!(cli.global.identity.as_deref(), Some("test"));
        let Command::Cleanup(args) = cli.command else {
            panic!("expected cleanup")
        };
        assert_eq!(args.repo.as_deref(), Some("demo"));
        assert!(!args.apply);
    }

    #[test]
    fn cleanup_apply_requires_a_single_candidate_and_repo() {
        for args in [
            vec!["--apply"],
            vec!["--candidate", "selected"],
            vec![
                "--repo",
                "demo",
                "--candidate",
                "one",
                "--candidate",
                "two",
                "--apply",
            ],
        ] {
            assert!(Cli::try_parse_from(["bosun", "cleanup"].into_iter().chain(args)).is_err());
        }
        let cli = Cli::try_parse_from([
            "bosun",
            "cleanup",
            "--repo",
            "demo",
            "--candidate",
            "selected",
            "--apply",
        ])
        .unwrap();
        let Command::Cleanup(args) = cli.command else {
            panic!("expected cleanup")
        };
        assert!(args.apply);
        assert_eq!(args.candidate.as_deref(), Some("selected"));
    }

    #[test]
    fn cleanup_displays_age_reason_protection_and_known_size() {
        let mut out = String::new();
        render(
            &CleanupInventory {
                identity: "test".to_owned(),
                apply_supported: false,
                entries: vec![CleanupEntry {
                    repo: "demo".to_owned(),
                    path: "worktrees/demo-1".to_owned(),
                    kind: CleanupKind::Worktree,
                    age_ms: Some(24_000),
                    bytes: Some(512),
                    protected: true,
                    reason: CleanupReason::Dirty,
                    candidate_id: None,
                }],
            },
            &mut out,
        );
        assert!(out.contains("test workspace cleanup (dry run)"), "{out}");
        assert!(
            out.contains("demo  worktrees/demo-1  protected (local changes or extra files, 24 s old, 512 bytes recorded)"),
            "{out}"
        );
    }
}
