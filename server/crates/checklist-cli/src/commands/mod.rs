mod channel;
#[cfg(any(target_os = "linux", not(test)))]
mod container_mcp;
#[cfg(all(target_os = "linux", not(test)))]
mod container_ro;
mod credentials;
mod integration;
mod run;
#[cfg(all(unix, not(test)))]
mod unix_credentials;

use checklist_cli_host::shim;
use clap::{Arg, ArgMatches, Command as Parser, value_parser};
use std::sync::LazyLock;

static DEFAULT_TOOL_TIMEOUT: LazyLock<String> = LazyLock::new(|| shim::DEFAULT_TIMEOUT.to_string());

#[cfg(not(test))]
pub(crate) use run::run;

pub(crate) enum Command {
    Server {
        command: ServerCommand,
    },
    Credentials(credentials::Credentials),
    Integration(integration::IntegrationCommand),
    Connect,
    Tools,
    Call {
        name: String,
        arguments: String,
        wait: Option<f64>,
    },
    Status {
        command_id: String,
        project_id: Option<String>,
    },
    Operation {
        operation_id: String,
        project_id: Option<String>,
        wait: Option<f64>,
    },
    Mcp {
        tool_timeout_secs: u32,
    },
    SupervisedMcp {
        tool_timeout_secs: u32,
    },
    ContainerMcp,
    #[cfg(target_os = "linux")]
    ContainerHost {
        config: std::path::PathBuf,
    },
    #[cfg(target_os = "linux")]
    ContainerWorkspaceStage,
    #[cfg(target_os = "macos")]
    MacSupervisor(checklist_cli_native::mac_supervisor::Mode),
    #[cfg(target_os = "macos")]
    MacWorkspaceStage,
    #[cfg(target_os = "macos")]
    MacFileProofHash,
    Host,
}

pub(crate) enum ServerCommand {
    Health { url: String },
}

impl Command {
    pub(crate) fn configure(cli: Parser) -> Parser {
        let cli = channel::configure(cli)
            .subcommand(server())
            .subcommand(credentials::parser())
            .subcommand(integration::parser())
            .subcommand(mcp())
            .subcommand(
                Parser::new("host")
                    .about("Run a provisioned machine host under its trusted supervisor"),
            );
        #[cfg(target_os = "linux")]
        let cli = cli
            .subcommand(container_host())
            .subcommand(Parser::new(checklist_cli_container_host::staging::SUBCOMMAND).hide(true));
        #[cfg(target_os = "macos")]
        let cli = add_mac_subcommands(cli);
        cli
    }

    pub(crate) fn from_matches(mut cli: ArgMatches) -> Self {
        let (name, mut args) = cli.remove_subcommand().expect("required subcommand");
        #[cfg(target_os = "macos")]
        if let Some(command) = mac_command(&name, &args) {
            return command;
        }
        match name.as_str() {
            "server" => Self::server_from_matches(&mut args),
            "credentials" => Self::Credentials(credentials::from_matches(args)),
            "integration" => Self::Integration(integration::from_matches(args)),
            "mcp" => Self::mcp_from_matches(&mut args),
            "host" => Self::Host,
            #[cfg(target_os = "linux")]
            checklist_cli_container_host::staging::SUBCOMMAND => Self::ContainerWorkspaceStage,
            #[cfg(target_os = "linux")]
            "container-host" => Self::ContainerHost {
                config: args
                    .remove_one("config")
                    .expect("required host configuration"),
            },
            _ => channel::from_matches(&name, args),
        }
    }

    fn server_from_matches(args: &mut ArgMatches) -> Self {
        let (_, mut health) = args.remove_subcommand().expect("required health command");
        Self::Server {
            command: ServerCommand::Health {
                url: health.remove_one("url").expect("required health URL"),
            },
        }
    }

    fn mcp_from_matches(args: &mut ArgMatches) -> Self {
        let tool_timeout_secs = args
            .remove_one("tool_timeout_secs")
            .expect("default MCP tool timeout");
        if args.get_flag("container") {
            Self::ContainerMcp
        } else if args.get_flag("supervised") {
            Self::SupervisedMcp { tool_timeout_secs }
        } else {
            Self::Mcp { tool_timeout_secs }
        }
    }
}

#[cfg(target_os = "macos")]
fn add_mac_subcommands(cli: Parser) -> Parser {
    cli.subcommand(mac_supervisor())
        .subcommand(Parser::new("mac-workspace-stage").hide(true))
        .subcommand(Parser::new("mac-file-proof-hash").hide(true))
}

#[cfg(target_os = "macos")]
fn mac_command(name: &str, args: &ArgMatches) -> Option<Command> {
    match name {
        "mac-supervisor" => Some(Command::MacSupervisor(mac_supervisor_mode(args))),
        "mac-workspace-stage" => Some(Command::MacWorkspaceStage),
        "mac-file-proof-hash" => Some(Command::MacFileProofHash),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn mac_supervisor_mode(args: &ArgMatches) -> checklist_cli_native::mac_supervisor::Mode {
    use checklist_cli_native::mac_supervisor::Mode;
    match (
        args.get_flag("initialize"),
        args.get_flag("pair"),
        args.get_flag("codex_exec"),
    ) {
        (true, _, _) => Mode::Initialize,
        (_, true, _) => Mode::Pair,
        (_, _, true) => Mode::CodexExec,
        _ => Mode::Listen,
    }
}

#[cfg(target_os = "macos")]
fn mac_supervisor() -> Parser {
    Parser::new("mac-supervisor")
        .about("Run the signed Mac machine supervisor")
        .arg(
            Arg::new("initialize")
                .long("initialize")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("pair")
                .long("pair")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with("initialize"),
        )
        .arg(
            Arg::new("codex_exec")
                .long("codex-exec")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with_all(["initialize", "pair"])
                .help("Read one prompt on stdin and run the approved Mac Codex exec workload"),
        )
}

fn mcp() -> Parser {
    Parser::new("mcp")
        .about("Serve MCP over standard input and output")
        .arg(
            Arg::new("supervised")
                .long("supervised")
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            Arg::new("container")
                .long("container")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with("supervised")
                .help("Pass standard input and output to the Nalgrove container host"),
        )
        .arg(
            Arg::new("tool_timeout_secs")
                .long("tool-timeout-secs")
                .value_name("TOOL_TIMEOUT_SECS")
                .default_value(DEFAULT_TOOL_TIMEOUT.as_str())
                .value_parser(value_parser!(u32).range(2..))
                .help("Match the MCP caller's per-tool timeout, in seconds"),
        )
}

#[cfg(target_os = "linux")]
fn container_host() -> Parser {
    Parser::new("container-host")
        .about("Run the root Nalgrove container host service")
        .arg(
            Arg::new("config")
                .long("config")
                .value_name("PATH")
                .required(true)
                .value_parser(value_parser!(std::path::PathBuf)),
        )
}

fn server() -> Parser {
    Parser::new("server")
        .about("Inspect a Checklist server")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Parser::new("health")
                .about("Check whether the server process is up")
                .arg(
                    Arg::new("url")
                        .long("url")
                        .value_name("URL")
                        .required(true)
                        .help("The server's base URL"),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: Vec<&str>) -> Command {
        Command::from_matches(
            Command::configure(Parser::new("checklist"))
                .try_get_matches_from(args)
                .unwrap(),
        )
    }

    #[test]
    fn mcp_and_supervised_shim_carry_their_tool_timeouts() {
        assert!(matches!(
            parse(vec!["checklist", "mcp"]),
            Command::Mcp {
                tool_timeout_secs: 60
            }
        ));
        assert!(matches!(
            parse(vec!["checklist", "mcp", "--supervised"]),
            Command::SupervisedMcp {
                tool_timeout_secs: 60
            }
        ));
        assert!(matches!(
            parse(vec!["checklist", "mcp", "--container"]),
            Command::ContainerMcp
        ));
        assert!(
            Command::configure(Parser::new("checklist"))
                .try_get_matches_from(["checklist", "mcp", "--container", "--supervised"])
                .is_err()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn container_host_takes_its_configuration_path() {
        let Command::ContainerHost { config } = parse(vec![
            "checklist",
            "container-host",
            "--config",
            "/etc/checklist-container-host/config.json",
        ]) else {
            panic!("container-host command");
        };
        assert_eq!(
            config,
            std::path::Path::new("/etc/checklist-container-host/config.json")
        );
        assert!(matches!(
            parse(vec!["checklist", "container-workspace-stage"]),
            Command::ContainerWorkspaceStage
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_supervisor_commands_have_distinct_entry_points() {
        use checklist_cli_native::mac_supervisor::Mode;

        assert!(matches!(
            parse(vec!["checklist", "mac-supervisor"]),
            Command::MacSupervisor(Mode::Listen)
        ));
        assert!(matches!(
            parse(vec!["checklist", "mac-supervisor", "--pair"]),
            Command::MacSupervisor(Mode::Pair)
        ));
        assert!(matches!(
            parse(vec!["checklist", "mac-supervisor", "--initialize"]),
            Command::MacSupervisor(Mode::Initialize)
        ));
        assert!(matches!(
            parse(vec!["checklist", "mac-supervisor", "--codex-exec"]),
            Command::MacSupervisor(Mode::CodexExec)
        ));
        assert!(
            crate::Cli::try_parse_from(["checklist", "mac-supervisor", "--pair", "--codex-exec",])
                .is_err()
        );
        assert!(matches!(
            parse(vec!["checklist", "mac-workspace-stage"]),
            Command::MacWorkspaceStage
        ));
        assert!(matches!(
            parse(vec!["checklist", "mac-file-proof-hash"]),
            Command::MacFileProofHash
        ));
    }
}
