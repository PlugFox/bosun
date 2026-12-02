//! The dry-run workspace cleanup inventory.

use std::fmt::Write as _;

use bosun_api::{CleanupInventory, CleanupParams, CleanupReason, method};
use clap::Args;

use crate::{Failure, Global, Section, connect, exit, identities, output};

#[derive(Debug, Args)]
pub(crate) struct CleanupArgs {
    /// Limit the inventory to this configured repository.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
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
    let inventory = client
        .call::<method::CleanupInventory>(&CleanupParams {
            identity: identity.clone(),
            repo: args.repo.clone(),
        })
        .await?;
    let section = Section::of(&inventory.identity, &inventory, render)?;
    Ok(output(global, vec![section]))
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
        let reason = match entry.reason {
            CleanupReason::CleanMerged => "clean checkout, commits reachable from target",
            CleanupReason::StaleAdmin => "stale Git admin entry",
            CleanupReason::EmptyQuarantine => "empty quarantined directory",
            CleanupReason::Active => "active worktree",
            CleanupReason::Retained => "retained worktree",
            CleanupReason::Leased => "item holds or awaits a lease",
            CleanupReason::Dirty => "local changes or extra files",
            CleanupReason::Unmerged => "commits outside target history",
            CleanupReason::OutsideRoot => "path escapes the workspace boundary",
            CleanupReason::Unresolved => "ownership or safety could not be verified",
        };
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
        let _ = writeln!(out, ")");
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
    }

    #[test]
    fn cleanup_displays_age_reason_protection_and_known_size() {
        let mut out = String::new();
        render(
            &CleanupInventory {
                identity: "test".to_owned(),
                entries: vec![CleanupEntry {
                    repo: "demo".to_owned(),
                    path: "worktrees/demo-1".to_owned(),
                    kind: CleanupKind::Worktree,
                    age_ms: Some(24_000),
                    bytes: Some(512),
                    protected: true,
                    reason: CleanupReason::Dirty,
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
