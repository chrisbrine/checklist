//! `checklist integration connect|edit --token-stdin` CLI subcommands (`CL-751`, §7.1).

#[path = "integration_broker.rs"]
mod broker;

#[cfg(not(test))]
use broker::{broker_exit_code, run_via_broker};
use checklist_integration_bridge::cli_stdin::StdinTarget;
#[cfg(not(test))]
use checklist_integration_bridge::cli_stdin::{
    StdinConnectOptions, stage_and_connect_with_default_client,
};
use checklist_integration_core::CredentialKind;
use clap::{Arg, ArgAction, ArgMatches, Command as Parser, value_parser};
use std::path::PathBuf;
#[cfg(not(test))]
use std::process::ExitCode;

const DEFAULT_BEARER_ENV: &str = "CHECKLIST_ACCESS_TOKEN";

pub(crate) struct IntegrationCommand {
    pub(crate) target: StdinTarget,
    pub(crate) bearer_env: String,
    bearer_credential: Option<String>,
    pub(crate) ca_cert: Option<PathBuf>,
    pub(crate) session_id: Option<String>,
}

pub(crate) fn parser() -> Parser {
    Parser::new("integration")
        .about("Manage external issue/error provider credentials via stdin staging")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(connect_parser())
        .subcommand(edit_parser())
}

fn connect_parser() -> Parser {
    add_common_args(
        Parser::new("connect")
            .about("Stage a provider token from stdin and connect an external account")
            .arg(Arg::new("provider").value_name("PROVIDER").required(true))
            .arg(
                Arg::new("token_stdin")
                    .long("token-stdin")
                    .action(ArgAction::SetTrue)
                    .required(true)
                    .help(
                        "Read the raw provider token from standard input (zeroized after staging)",
                    ),
            ),
    )
}

fn edit_parser() -> Parser {
    add_common_args(
        Parser::new("edit")
            .about("Stage a replacement token from stdin and rotate a connected account")
            .arg(
                Arg::new("connection_id")
                    .value_name("CONNECTION_ID")
                    .required(true),
            )
            .arg(
                Arg::new("provider")
                    .long("provider")
                    .value_name("PROVIDER")
                    .required(true),
            )
            .arg(
                Arg::new("expected_revision")
                    .long("expected-revision")
                    .value_name("REVISION")
                    .required(true)
                    .value_parser(value_parser!(i64)),
            )
            .arg(
                Arg::new("replace_token_stdin")
                    .long("replace-token-stdin")
                    .visible_alias("token-stdin")
                    .action(ArgAction::SetTrue)
                    .required(true)
                    .help(
                        "Read the replacement token from standard input (zeroized after staging)",
                    ),
            ),
    )
}

fn add_common_args(cmd: Parser) -> Parser {
    cmd.arg(Arg::new("host").long("host").value_name("HOST"))
        .arg(
            Arg::new("account_display")
                .long("account-display")
                .value_name("DISPLAY"),
        )
        .arg(
            Arg::new("credential_kind")
                .long("credential-kind")
                .value_name("KIND")
                .value_parser(parse_credential_kind),
        )
        .arg(
            Arg::new("bearer_env")
                .long("bearer-env")
                .value_name("ENV_VAR")
                .default_value(DEFAULT_BEARER_ENV),
        )
        .arg(
            Arg::new("bearer_credential")
                .long("bearer-credential")
                .value_name("NAME")
                .conflicts_with("bearer_env")
                .help("Use a private credential saved with --purpose checklist-access-token"),
        )
        .arg(
            Arg::new("ca_cert")
                .long("ca-cert")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("session_id")
                .long("session-id")
                .value_name("UUID")
                .help("Disambiguate live broker session when a provider serves multiple conversations"),
        )
}

pub(crate) fn from_matches(mut matches: ArgMatches) -> IntegrationCommand {
    let (name, mut args) = matches
        .remove_subcommand()
        .expect("required integration subcommand");
    let host = args.remove_one("host");
    let account_display = args.remove_one("account_display");
    let credential_kind = args.remove_one("credential_kind");
    let bearer_env = args
        .remove_one("bearer_env")
        .expect("default bearer env var");
    let ca_cert = args.remove_one("ca_cert");
    let session_id = args.remove_one("session_id");
    let target = match name.as_str() {
        "connect" => StdinTarget::Connect {
            provider_id: args.remove_one("provider").expect("required provider"),
            host,
            credential_kind,
            account_display,
        },
        "edit" => StdinTarget::Edit {
            connection_id: args
                .remove_one("connection_id")
                .expect("required connection_id"),
            provider_id: args.remove_one("provider").expect("required provider"),
            expected_revision: args
                .remove_one("expected_revision")
                .expect("required expected_revision"),
            host,
            credential_kind,
            account_display,
        },
        _ => unreachable!("Clap validates the integration subcommand"),
    };
    IntegrationCommand {
        target,
        bearer_env,
        bearer_credential: args.remove_one("bearer_credential"),
        ca_cert,
        session_id,
    }
}

fn parse_credential_kind(raw: &str) -> Result<CredentialKind, String> {
    let kind: CredentialKind = serde_json::from_value(serde_json::Value::String(raw.to_owned()))
        .map_err(|_| format!("unsupported credential_kind '{raw}'"))?;
    if matches!(kind, CredentialKind::VaultReference) {
        return Err("vault_reference cannot be staged via --token-stdin".to_owned());
    }
    Ok(kind)
}

#[cfg(not(test))]
pub(crate) async fn run(
    server: &str,
    cmd: IntegrationCommand,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let bearer_token = match &cmd.bearer_credential {
        Some(name) => Some(super::credentials::load_bearer(name)?),
        None => std::env::var(&cmd.bearer_env).ok().and_then(|mut raw| {
            let token = raw.trim().to_owned();
            checklist_client::commands::zeroize_string(&mut raw);
            (!token.is_empty()).then_some(token)
        }),
    };
    let mut stdin = std::io::stdin().lock();
    if let Some(bearer_token) = bearer_token {
        let mut opts = StdinConnectOptions {
            base_url: server.to_owned(),
            bearer_token,
            command_id: None,
            admission: None,
            target: cmd.target,
        };
        let reply =
            stage_and_connect_with_default_client(&opts, cmd.ca_cert.as_deref(), &mut stdin).await;
        checklist_client::commands::zeroize_string(&mut opts.bearer_token);
        println!("{}", serde_json::to_string(&reply?)?);
        return Ok(ExitCode::SUCCESS);
    }
    let reply = run_via_broker(server, &cmd, &mut stdin).await?;
    println!("{}", serde_json::to_string(&reply)?);
    Ok(broker_exit_code(&reply))
}

#[cfg(test)]
#[path = "integration_tests.rs"]
mod tests;
