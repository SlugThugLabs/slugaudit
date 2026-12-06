//! Deregistration (`disconnect`) policy: verified CLI `mcp remove` dispatch and
//! JSON/JSONC config cleanup for files SlugAudit writes.

use super::ConnectError;
use super::cli as connect_cli;
use super::config_file::remove_json_slugaudit;
use super::exec::{DisconnectOutcome, installed_cli};
use super::guidance;
use super::registry_types::{AgentDef, Strategy};
use std::path::Path;

/// Result of attempting the CLI `mcp remove` route during [`disconnect_agent`].
enum CliDisconnect {
    /// Agent is not CLI-driven or its verified CLI executable is not installed.
    NotApplicable,
    /// Client CLI `mcp remove` exited successfully.
    Removed,
    /// Client CLI failed; caller decides whether a JSON fallback rescues it.
    Failed {
        cli: &'static str,
        error: ConnectError,
    },
}

fn try_cli_disconnect(agent: &AgentDef) -> CliDisconnect {
    if !matches!(agent.strategy, Strategy::CliDirect) {
        return CliDisconnect::NotApplicable;
    }
    let Some(cli) = installed_cli(agent) else {
        return CliDisconnect::NotApplicable;
    };
    match connect_cli::run_remove(agent, cli) {
        Ok(()) => CliDisconnect::Removed,
        Err(error) => CliDisconnect::Failed { cli, error },
    }
}

fn try_json_disconnect(agent: &AgentDef, home: Option<&Path>) -> Result<bool, ConnectError> {
    if !agent.writes_config_file() || agent.shape.write_section().is_none() {
        return Ok(false);
    }
    let Some(path) = home.and_then(|dir| agent.config.resolve(dir)) else {
        return Ok(false);
    };
    remove_json_slugaudit(&path, agent.shape.sections())
}

/// Removes SlugAudit from one agent: the CLI route when its verified binary is
/// present, and the file entry only for configs this tool writes.
///
/// # Errors
///
/// Fails when the config file entry cannot be read or rewritten, when the
/// client's remove command fails and no fallback JSON entry rescued it, or when
/// a CLI-only client's config still contains `slugaudit` while its CLI is
/// absent from `PATH`.
pub fn disconnect_agent(
    agent: &AgentDef,
    home: Option<&Path>,
) -> Result<DisconnectOutcome, ConnectError> {
    if agent.config.is_usable()
        && let Some(dir) = home
        && !agent.is_connected(Some(dir))?
    {
        return Ok(DisconnectOutcome::NothingToDo);
    }
    let allow_fallback =
        home.is_some() && agent.file_fallback && agent.shape.write_section().is_some();
    let cli_outcome = try_cli_disconnect(agent);
    if !allow_fallback && let CliDisconnect::Failed { error, .. } = cli_outcome {
        return Err(error);
    }
    let json_removed = try_json_disconnect(agent, home)?;
    match (cli_outcome, json_removed) {
        (CliDisconnect::Failed { cli, error }, true) => {
            tracing::warn!(
                agent = agent.id,
                cli,
                error = %error,
                "CLI remove failed, but fallback JSON entry was removed",
            );
            Ok(DisconnectOutcome::Disconnected)
        }
        (CliDisconnect::Failed { error, .. }, false) => Err(error),
        (CliDisconnect::Removed, _) | (CliDisconnect::NotApplicable, true) => {
            Ok(DisconnectOutcome::Disconnected)
        }
        (CliDisconnect::NotApplicable, false) => {
            if agent.strategy == Strategy::CliDirect
                && let Some(cli) = agent.cli
                && agent.is_connected(home)?
            {
                return Err(ConnectError::DisconnectCliMissing {
                    agent: agent.display_name.to_owned(),
                    cli: cli.to_owned(),
                    path: guidance::target(agent, home),
                });
            }
            Ok(DisconnectOutcome::NothingToDo)
        }
    }
}
