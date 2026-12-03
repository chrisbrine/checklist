mod commands;
mod host;
#[path = "move_tool/export/mod.rs"] mod move_tool;
#[path = "move_tool/import/mod.rs"] pub mod move_import;
mod shim;
pub mod source_capture;
#[path = "providers/codex_cli/mod.rs"] mod providers;
#[path = "providers/codex_desktop/mod.rs"] pub mod desktop_providers;
#[path = "providers/codex_handoff/mod.rs"] pub mod codex_handoff;
#[path = "providers/t3/mod.rs"] pub mod t3;

use checklist_client::commands::DEFAULT_ORIGIN;
use clap::Parser;
use commands::Command;
use std::process::ExitCode;

#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Canonical HTTPS origin for this conversation.
    #[arg(long, global = true, default_value = DEFAULT_ORIGIN)]
    server: String,
    #[command(subcommand)]
    command: Command,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if let Some(code) = move_import::dispatch() { return code; }
    if let Some(code) = move_tool::dispatch() { return code; }
    if let Some(code) = providers::dispatch().await { return code; }
    let cli = Cli::parse();
    if !matches!(cli.command, Command::Server { .. })
        && checklist_client::commands::validate_origin(&cli.server).is_err()
    {
        eprintln!("Checklist requires a canonical HTTPS server origin.");
        return ExitCode::FAILURE;
    }
    match commands::run(&cli.server, cli.command).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Checklist: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_health_shim_and_wait() {
        let version = Cli::try_parse_from(["checklist", "--version"])
            .err()
            .unwrap();
        assert_eq!(version.kind(), clap::error::ErrorKind::DisplayVersion);
        let health = Cli::try_parse_from([
            "checklist",
            "server",
            "health",
            "--url",
            "http://127.0.0.1:8080",
        ])
        .unwrap();
        assert!(matches!(health.command, Command::Server { .. }));
        let shim =
            Cli::try_parse_from(["checklist", "--server", "https://example.test", "mcp"]).unwrap();
        assert_eq!(shim.server, "https://example.test");
        assert!(matches!(
            shim.command,
            Command::Mcp {
                tool_timeout_secs: 60
            }
        ));
        let call =
            Cli::try_parse_from(["checklist", "call", "operation_get", "--wait=0.25"]).unwrap();
        assert!(matches!(
            call.command,
            Command::Call {
                wait: Some(0.25),
                ..
            }
        ));
    }
}
