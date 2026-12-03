#[cfg(not(test))]
mod run;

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
    Host,
}

pub(crate) enum ServerCommand {
    Health { url: String },
}

impl Command {
    pub(crate) fn configure(cli: Parser) -> Parser {
        cli.subcommand(server())
            .subcommand(
                Parser::new("connect")
                    .about("Open the trusted conversation connection and read its status"),
            )
            .subcommand(
                Parser::new("tools").about("List the tools available to the verified conversation"),
            )
            .subcommand(
                Parser::new("call")
                    .about("Call a tool using the trusted conversation channel")
                    .arg(Arg::new("name").value_name("NAME").required(true))
                    .arg(
                        Arg::new("arguments")
                            .value_name("ARGUMENTS")
                            .default_value("{}"),
                    )
                    .arg(wait().help(
                        "Observe the operation after an accepted reply. Defaults to 45 seconds",
                    )),
            )
            .subcommand(
                Parser::new("command-status")
                    .about("Look up the receipt for a previously submitted command")
                    .arg(
                        Arg::new("command_id")
                            .value_name("COMMAND_ID")
                            .required(true),
                    )
                    .arg(project_id()),
            )
            .subcommand(
                Parser::new("operation")
                    .about("Inspect a durable operation without starting work")
                    .arg(
                        Arg::new("operation_id")
                            .value_name("OPERATION_ID")
                            .required(true),
                    )
                    .arg(project_id())
                    .arg(wait()),
            )
            .subcommand(
                Parser::new("mcp")
                    .about("Serve MCP over standard input and output")
                    .arg(
                        Arg::new("tool_timeout_secs")
                            .long("tool-timeout-secs")
                            .value_name("TOOL_TIMEOUT_SECS")
                            .default_value(DEFAULT_TOOL_TIMEOUT.as_str())
                            .value_parser(value_parser!(u32).range(2..))
                            .help("Match the MCP caller's per-tool timeout, in seconds"),
                    ),
            )
            .subcommand(
                Parser::new("host")
                    .about("Run a provisioned machine host under its trusted supervisor"),
            )
    }

    pub(crate) fn from_matches(mut cli: ArgMatches) -> Self {
        let (name, mut args) = cli.remove_subcommand().expect("required subcommand");
        match name.as_str() {
            "server" => {
                let (_, mut health) = args.remove_subcommand().expect("required health command");
                Self::Server {
                    command: ServerCommand::Health {
                        url: health.remove_one("url").expect("required health URL"),
                    },
                }
            }
            "connect" => Self::Connect,
            "tools" => Self::Tools,
            "call" => Self::Call {
                name: args.remove_one("name").expect("required tool name"),
                arguments: args
                    .remove_one("arguments")
                    .expect("default tool arguments"),
                wait: args.remove_one("wait"),
            },
            "command-status" => Self::Status {
                command_id: args.remove_one("command_id").expect("required command ID"),
                project_id: args.remove_one("project_id"),
            },
            "operation" => Self::Operation {
                operation_id: args
                    .remove_one("operation_id")
                    .expect("required operation ID"),
                project_id: args.remove_one("project_id"),
                wait: args.remove_one("wait"),
            },
            "mcp" => Self::Mcp {
                tool_timeout_secs: args
                    .remove_one("tool_timeout_secs")
                    .expect("default MCP tool timeout"),
            },
            "host" => Self::Host,
            _ => unreachable!("Clap validates the subcommand"),
        }
    }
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

fn project_id() -> Arg {
    Arg::new("project_id")
        .long("project-id")
        .value_name("PROJECT_ID")
}

fn wait() -> Arg {
    Arg::new("wait")
        .long("wait")
        .value_name("WAIT")
        .num_args(0..=1)
        .require_equals(true)
        .default_missing_value("45")
        .value_parser(value_parser!(f64))
}
