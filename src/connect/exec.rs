//! Registration (`connect`) and deregistration (`disconnect`) policy:
//! verified CLI dispatch (`mcp add` / `mcp remove`) and JSON/JSONC config
//! fallback for files SlugAudit writes.

use super::ConnectError;
use super::cli as connect_cli;
use super::config_file::write_agent_config;
use super::guidance;
use super::registry_types::{AgentDef, Strategy};
use std::path::Path;

/// How [`connect_agent`] completed a registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectRoute {
    /// Registered through the client's own `mcp add` CLI command.
    Cli,
    /// Registered by writing the client's config file directly.
    ConfigFile,
}

/// What a disconnect actually did, so the caller does not report success for
/// a no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectOutcome {
    /// At least one registration route was touched.
    Disconnected,
    /// There was no config entry and no installed client CLI to remove.
    NothingToDo,
}

pub(super) fn installed_cli(agent: &AgentDef) -> Option<&'static str> {
    agent.cli.filter(|cli| crate::probe::cli_installed(cli))
}

fn can_write_fallback(agent: &AgentDef) -> bool {
    agent.file_fallback && guidance::config_writable(agent)
}

fn prepare_add(
    agent: &AgentDef,
    binary: &Path,
    cli: &str,
) -> Result<(Vec<String>, String), ConnectError> {
    let args = connect_cli::add_args(agent, binary)?;
    let attempted = connect_cli::display_command(cli, &args);
    Ok((args, attempted))
}

/// Registers SlugAudit with one agent: its CLI when verified to have one, its
/// config file when the written shape is established, otherwise an actionable
/// refusal — never a guessed write.
///
/// # Errors
///
/// Every refusal names what was tried and the manual step that works.
pub fn connect_agent(
    agent: &AgentDef,
    binary: &Path,
    home: Option<&Path>,
) -> Result<ConnectRoute, ConnectError> {
    match agent.strategy {
        Strategy::ConfigFile | Strategy::CliInteractiveOnly => {
            write_and_report(agent, binary, home, None).map(|()| ConnectRoute::ConfigFile)
        }
        Strategy::CliDirect => connect_via_cli(agent, binary, home),
        Strategy::Unknown => Err(guidance::refusal(agent, binary, home)),
    }
}

/// Writes the client config and, when the write fails, prints the failure
/// guidance before returning the error.
fn write_and_report(
    agent: &AgentDef,
    binary: &Path,
    home: Option<&Path>,
    note: Option<&str>,
) -> Result<(), ConnectError> {
    write_agent_config(agent, binary, home, note).map_err(|err| {
        let action = format!("write {}", guidance::target(agent, home));
        report_failure(agent, &action, None, None, err)
    })
}

fn connect_via_cli(
    agent: &AgentDef,
    binary: &Path,
    home: Option<&Path>,
) -> Result<ConnectRoute, ConnectError> {
    if let Some(cli) = installed_cli(agent) {
        return run_installed_cli(agent, binary, home, cli);
    }
    let Some(cli) = agent.cli else {
        return Err(guidance::refusal(agent, binary, home));
    };
    if can_write_fallback(agent) {
        let note = guidance::fallback_note(agent, home, cli, "was not found on PATH");
        return write_and_report(agent, binary, home, Some(&note))
            .map(|()| ConnectRoute::ConfigFile);
    }
    let (_, display) = prepare_add(agent, binary, cli)?;
    Err(guidance::cli_absent(agent, cli, &display))
}

fn run_installed_cli(
    agent: &AgentDef,
    binary: &Path,
    home: Option<&Path>,
    cli: &str,
) -> Result<ConnectRoute, ConnectError> {
    let (args, attempted) = prepare_add(agent, binary, cli)?;
    match connect_cli::run_add(cli, &args) {
        Ok(()) => {
            guidance::print_lines(&guidance::success_lines(
                agent,
                &format!("Ran: {attempted}"),
            ))?;
            Ok(ConnectRoute::Cli)
        }
        Err(cli_err) if can_write_fallback(agent) => {
            let note = guidance::fallback_note(
                agent,
                home,
                cli,
                &format!("rejected `mcp add` ({cli_err})"),
            );
            write_agent_config(agent, binary, home, Some(&note))
                .map(|()| ConnectRoute::ConfigFile)
                .map_err(|file_err| {
                    let action = format!("write {}", guidance::target(agent, home));
                    let why = format!("{cli_err}; the file fallback failed too: {file_err}");
                    report_failure(agent, &action, Some(&attempted), Some(why), cli_err)
                })
        }
        Err(cli_err) => Err(report_failure(
            agent,
            &attempted,
            Some(&attempted),
            None,
            cli_err,
        )),
    }
}

fn report_failure(
    agent: &AgentDef,
    attempted: &str,
    hint: Option<&str>,
    detail: Option<String>,
    source: ConnectError,
) -> ConnectError {
    let why = match detail {
        Some(detail) => detail,
        None => source.to_string(),
    };
    guidance::keep_source_error(
        source,
        guidance::print_lines(&guidance::failure_lines(agent, attempted, hint, &why)),
    )
}

#[cfg(test)]
use super::disconnect_agent;

#[cfg(test)]
#[path = "exec_tests.rs"]
mod tests;
