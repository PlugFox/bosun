//! The exact local landing tip's full check, rendered as a bounded Telegram reply.

use std::fmt::Write as _;

use bosun_api::{BatchCheckState, CurrentBatchCheckState, rpc::code};
use bosun_config::Config;
use bosun_store::Reader;

use super::report::cap;
use crate::overview::{current_batch_check, now_ms};
use crate::repo_set::Snapshot;

pub(super) const UNAVAILABLE: &str = "Batch check unavailable.";

pub(super) async fn answer(
    reader: &Reader,
    config: &Config,
    repos: &Snapshot,
    repo: Option<&str>,
) -> String {
    let repo = match (repo, repos.list.as_slice()) {
        (Some(repo), _) => repo,
        (None, [(repo, _)]) => repo,
        (None, []) => return "No repositories are available.".to_owned(),
        (None, _) => {
            return "Choose a repository with /batch [repo] or /menu [repo].".to_owned();
        }
    };
    let status = match current_batch_check(reader, config, repos, repo).await {
        Ok(status) => status,
        Err(error) if error.code == code::NOT_FOUND => {
            return "Unknown repository. Use its exact configured name or check /queue.".to_owned();
        }
        Err(_) => return UNAVAILABLE.to_owned(),
    };
    let mut text = format!("Batch check for {}", cap(repo, 80));
    if let Some(commit) = &status.current_commit {
        let _ = write!(text, " ({})", &commit[..8]);
    }

    // Mutant (`mutant_next_tg_batch_reports_old_pass`): substitute a historical pass for an
    // unchecked tip's result.
    let check = if bosun_mutant::mutant!("mutant_next_tg_batch_reports_old_pass")
        && status.state == CurrentBatchCheckState::Unchecked
    {
        status
            .last_attempt
            .filter(|check| check.state == BatchCheckState::Passed)
    } else {
        status.check
    };
    match status.state {
        CurrentBatchCheckState::Disabled => text.push_str(" - disabled for this repository"),
        CurrentBatchCheckState::UnknownTip => text.push_str(" - local tip unavailable"),
        CurrentBatchCheckState::Skipped => text.push_str(" - unchecked (skipped)"),
        CurrentBatchCheckState::Unchecked | CurrentBatchCheckState::Checked => {
            let Some(check) = check else {
                text.push_str(" - unchecked");
                return text;
            };
            let state = match check.state {
                BatchCheckState::Queued => "queued",
                BatchCheckState::InProgress => "running",
                BatchCheckState::Failed => "failed",
                BatchCheckState::Passed => "passed",
                BatchCheckState::Interrupted => "interrupted",
            };
            let _ = write!(text, " - {state}");
            let now = now_ms();
            for (label, time) in [
                ("Queued", Some(check.queued_ms)),
                ("Started", check.started_ms),
                ("Finished", check.ended_ms),
            ] {
                if let Some(time) = time {
                    let age = now.saturating_sub(time).max(0) / 1000;
                    let _ = write!(text, "\n{label} {age}s ago");
                }
            }
        }
    }
    text
}
