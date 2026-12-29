mod commands;

use checklist_client::commands::DEFAULT_ORIGIN;
use clap::{Arg, Command as Parser};
use commands::Command;
use std::ffi::OsString;
#[cfg(not(test))]
use std::process::ExitCode;

#[cfg(all(not(test), target_os = "linux"))]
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
fn main() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let parsed = Cli::try_parse_from(std::env::args_os());
    #[cfg(target_os = "linux")]
    let parsed = match parsed {
        Ok(Cli {
            server,
            command: Command::ContainerHost { config },
        }) => return run_container_host(&server, &config),
        other => other,
    };
    run_in_current_thread(parsed)
}

#[cfg(all(not(test), target_os = "linux"))]
fn run_container_host(server: &str, config: &std::path::Path) -> ExitCode {
    if !valid_origin(server) {
        return ExitCode::FAILURE;
    }
    match checklist_cli_container_host::run_from_config(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Checklist: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(test))]
fn run_in_current_thread(parsed: Result<Cli, clap::Error>) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Checklist: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run_cli(parsed))
}

#[cfg(not(test))]
async fn run_cli(parsed: Result<Cli, clap::Error>) -> ExitCode {
    if let Some(code) = checklist_cli_native::dispatch().await {
        return code;
    }
    let cli = parsed.unwrap_or_else(|error| error.exit());
    if !matches!(cli.command, Command::Server { .. }) && !valid_origin(&cli.server) {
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

#[cfg(not(test))]
fn valid_origin(server: &str) -> bool {
    if checklist_client::commands::validate_origin(server).is_err() {
        eprintln!("Checklist requires a canonical HTTPS server origin.");
        return false;
    }
    true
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
}
