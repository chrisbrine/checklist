use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a Checklist server.
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
}

#[derive(Subcommand)]
enum ServerCommand {
    /// Check whether the server process is up.
    Health {
        /// The server's base URL.
        #[arg(long)]
        url: String,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let Command::Server {
        command: ServerCommand::Health { url },
    } = Cli::parse().command;

    match checklist_client::health::check(&url).await {
        Ok(()) => {
            println!("ok");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("server health check failed: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_and_server_health() {
        let version = Cli::try_parse_from(["checklist", "--version"])
            .err()
            .unwrap();
        assert_eq!(version.kind(), clap::error::ErrorKind::DisplayVersion);
        let cli = Cli::try_parse_from([
            "checklist",
            "server",
            "health",
            "--url",
            "http://127.0.0.1:8080",
        ])
        .unwrap();
        let Command::Server {
            command: ServerCommand::Health { url },
        } = cli.command;
        assert_eq!(url, "http://127.0.0.1:8080");
    }
}
