use super::Command;
use clap::{Arg, ArgMatches, Command as Parser, value_parser};

pub(super) fn configure(cli: Parser) -> Parser {
    cli.subcommand(
        Parser::new("connect")
            .about("Open the trusted conversation connection and read its status"),
    )
    .subcommand(Parser::new("tools").about("List the tools available to the verified conversation"))
    .subcommand(
        Parser::new("call")
            .about("Call a tool using the trusted conversation channel")
            .arg(Arg::new("name").value_name("NAME").required(true))
            .arg(
                Arg::new("arguments")
                    .value_name("ARGUMENTS")
                    .default_value("{}"),
            )
            .arg(
                wait()
                    .help("Observe the operation after an accepted reply. Defaults to 45 seconds"),
            ),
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
}

pub(super) fn from_matches(name: &str, mut args: ArgMatches) -> Command {
    match name {
        "connect" => Command::Connect,
        "tools" => Command::Tools,
        "call" => Command::Call {
            name: args.remove_one("name").expect("required tool name"),
            arguments: args
                .remove_one("arguments")
                .expect("default tool arguments"),
            wait: args.remove_one("wait"),
        },
        "command-status" => Command::Status {
            command_id: args.remove_one("command_id").expect("required command ID"),
            project_id: args.remove_one("project_id"),
        },
        "operation" => Command::Operation {
            operation_id: args
                .remove_one("operation_id")
                .expect("required operation ID"),
            project_id: args.remove_one("project_id"),
            wait: args.remove_one("wait"),
        },
        _ => unreachable!("Clap validates the subcommand"),
    }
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
