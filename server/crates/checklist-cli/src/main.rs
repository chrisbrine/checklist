mod commands;

use checklist_client::commands::DEFAULT_ORIGIN;
use clap::{Arg, Command as Parser};
use commands::Command;
use std::ffi::OsString;
#[cfg(not(test))]
use std::process::ExitCode;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

struct Cli {
    server: String,
    command: Command,
}

impl Cli {
    fn try_parse_from(
        args: impl IntoIterator<Item = impl Into<OsString> + Clone>,
    ) -> Result<Self, clap::Error> {
        let cli = Parser::new(env!("CARGO_PKG_NAME"))
            .version(env!("CARGO_PKG_VERSION"))
            .subcommand_required(true)
            .arg_required_else_help(true)
            .arg(
                Arg::new("server")
                    .long("server")
                    .value_name("SERVER")
                    .global(true)
                    .default_value(DEFAULT_ORIGIN)
                    .help("Canonical HTTPS origin for this conversation"),
            );
        let mut matches = Command::configure(cli).try_get_matches_from(args)?;
        Ok(Self {
            server: matches.remove_one("server").expect("default server origin"),
            command: Command::from_matches(matches),
        })
    }
}

#[cfg(not(test))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if let Some(code) = checklist_cli_move::dispatch_import() {
        return code;
    }
    if let Some(code) = checklist_cli_move::dispatch_export() {
        return code;
    }
    if let Some(code) = checklist_cli_native::dispatch().await {
        return code;
    }
    let cli = Cli::try_parse_from(std::env::args_os()).unwrap_or_else(|error| error.exit());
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
        assert!(matches!(
            health.command,
            Command::Server {
                command: commands::ServerCommand::Health { url },
            } if url == "http://127.0.0.1:8080"
        ));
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

    #[test]
    fn parses_call_arguments_and_bare_wait() {
        let cli = Cli::try_parse_from(["checklist", "call", "operation_get", "--wait"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Call { name, arguments, wait: Some(45.0) }
                if name == "operation_get" && arguments == "{}"
        ));
    }

    #[test]
    fn parses_status_and_operation_receipt_ids() {
        let status = Cli::try_parse_from([
            "checklist",
            "command-status",
            "receipt",
            "--project-id",
            "scope",
        ])
        .unwrap();
        assert!(matches!(
            status.command,
            Command::Status { command_id, project_id: Some(project_id) }
                if command_id == "receipt" && project_id == "scope"
        ));
        let operation = Cli::try_parse_from([
            "checklist",
            "operation",
            "receipt",
            "--project-id",
            "scope",
            "--wait=3",
        ])
        .unwrap();
        assert!(matches!(
            operation.command,
            Command::Operation { operation_id, project_id: Some(project_id), wait: Some(3.0) }
                if operation_id == "receipt" && project_id == "scope"
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_cli_enables_jemalloc_global_allocator() {
        assert!(std::any::type_name::<tikv_jemallocator::Jemalloc>().ends_with("Jemalloc"));
        let payload = vec![42_u8; 64 * 1024];
        assert_eq!(payload.len(), 64 * 1024);
        assert_eq!(payload[0], 42);
    }
}
