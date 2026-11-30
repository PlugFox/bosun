//! `bosun lease clear <instance>` (#206, #8 "Leases"): lifts the quarantine of a resource
//! instance, the only way one ends.
//!
//! - A probed device that did not answer within its `quarantine_grace` after a run is
//!   quarantined: every card that needs it stays in Ready and `bosun with` is refused it, until
//!   an operator clears it here. The instance is named as `bosun`'s Resources tab and
//!   `lease.list` show it: `<name>`, `<name>/<identity>` or `<name>/<repo>`.
//! - It connects, reads the operator token (as `pause` does, `control.rs`) and calls
//!   `lease.clear` for the identity: `--identity`, else the configuration's only identity; with
//!   several, `--identity` is required (exit 2). The daemon refuses an instance the identity
//!   cannot lease (exit 1).
//! - Text: `resource <instance>: its quarantine is cleared`, exit 0. An instance that was not
//!   quarantined (free, or only watched after a run: a watch ends by itself) is exit 1 with
//!   `bosun: resource <instance> is not quarantined`, since an operator who typed a wrong name
//!   should see it. `--format json` prints the `lease.clear` result, with the same exit code.
//! - It is not a row of `bosun_client::actions::ACTIONS`: a TUI key for it is later work, and
//!   the CLI's tests hold every action to a command, not every command to an action.

use bosun_api::{ClearParams, ClearResult, method};
use clap::Subcommand;

use crate::{Failure, Format, Global, exit};

#[derive(Debug, Subcommand)]
pub(crate) enum LeaseCommand {
    /// Lifts the quarantine of a resource instance (`<name>`, `<name>/<identity>` or
    /// `<name>/<repo>`, as the Resources tab names it); exits 1 when it was not quarantined.
    #[command(after_help = crate::EXIT_CODES)]
    Clear {
        /// The resource instance.
        #[arg(value_name = "INSTANCE")]
        instance: String,
    },
}

/// Runs a `lease` command.
pub(crate) async fn run(global: &Global, command: &LeaseCommand) -> Result<String, Failure> {
    match command {
        LeaseCommand::Clear { instance } => clear(global, instance).await,
    }
}

/// `lease clear <instance>`.
async fn clear(global: &Global, instance: &str) -> Result<String, Failure> {
    let identity = crate::with::one_identity(global, None, "pass --identity")?;
    let (mut client, operator) = crate::control::connect_operator(global).await?;
    let result = client
        .call::<method::LeaseClear>(&ClearParams {
            operator,
            identity,
            resource: instance.to_owned(),
        })
        .await?;
    cleared(global.format, instance, &result)
}

/// What `lease clear` prints for `result`, and its exit code: 0 when the instance was
/// cleared, 1 when it was not quarantined.
fn cleared(format: Format, instance: &str, result: &ClearResult) -> Result<String, Failure> {
    let text = match format {
        Format::Json => {
            let mut text = serde_json::to_string_pretty(result).unwrap_or_default();
            text.push('\n');
            text
        }
        _ if result.cleared => format!("resource {instance}: its quarantine is cleared\n"),
        _ => String::new(),
    };
    // Mutant (`mutant_cli_lease_clear_nothing_succeeds`): nothing cleared exits 0.
    if result.cleared || bosun_mutant::mutant!("mutant_cli_lease_clear_nothing_succeeds") {
        return Ok(text);
    }
    Err(Failure::new(
        exit::FAILED,
        format!("resource {instance} is not quarantined"),
    )
    .with_stdout(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clear of an instance that was not quarantined exits 1 and says so; a clear exits 0
    /// with the cleared line. `mutant_cli_lease_clear_nothing_succeeds` exits 0 for nothing.
    #[test]
    fn lease_clear_of_nothing_quarantined_exits_one() {
        let nothing = cleared(Format::Text, "rig", &ClearResult { cleared: false })
            .expect_err("nothing was cleared");
        assert_eq!(nothing.code, exit::FAILED);
        assert_eq!(nothing.message, "resource rig is not quarantined");
        assert_eq!(nothing.stdout, "");

        let done = cleared(Format::Text, "rig", &ClearResult { cleared: true }).unwrap();
        assert_eq!(done, "resource rig: its quarantine is cleared\n");

        let json = cleared(Format::Json, "rig", &ClearResult { cleared: false })
            .expect_err("nothing was cleared");
        assert_eq!(json.code, exit::FAILED);
        assert!(
            json.stdout.contains("\"cleared\": false"),
            "{}",
            json.stdout
        );
    }
}
