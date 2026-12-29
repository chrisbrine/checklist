//! Local credentials are accepted on stdin only. No command prints their contents.

use clap::{Arg, ArgMatches, Command as Parser};

pub(crate) enum Credentials {
    Save { name: String, purpose: String },
    Verify,
}

pub(super) fn parser() -> Parser {
    Parser::new("credentials")
        .about("Manage the private credential store for this user")
        .subcommand_required(true)
        .subcommand(Parser::new("verify").about("Open and verify the private store directory"))
        .subcommand(
            Parser::new("save")
                .about("Save a credential from stdin (up to 32 KiB)")
                .arg(Arg::new("name").value_name("NAME").required(true))
                .arg(Arg::new("purpose").long("purpose").value_name("PURPOSE").required(true)
                    .help("Use checklist-access-token for integration bearer tokens (up to 8192 bytes)")),
        )
}

pub(super) fn from_matches(mut args: ArgMatches) -> Credentials {
    let (action, mut args) = args
        .remove_subcommand()
        .expect("required credential action");
    match action.as_str() {
        "save" => Credentials::Save {
            name: args.remove_one("name").expect("required name"),
            purpose: args.remove_one("purpose").expect("required purpose"),
        },
        "verify" => Credentials::Verify,
        _ => unreachable!("Clap validates the credential action"),
    }
}

#[cfg(not(test))]
mod store;

#[cfg(not(test))]
pub(super) use store::{load_bearer, run};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};

    #[test]
    fn parses_credentials_with_no_command_line_secret() {
        let args = [
            "checklist",
            "credentials",
            "save",
            "work",
            "--purpose",
            "demo",
        ];
        let parsed = Cli::try_parse_from(args).unwrap();
        assert!(matches!(parsed.command,
            Command::Credentials(Credentials::Save { name, purpose })
            if name == "work" && purpose == "demo"));
        assert!(Cli::try_parse_from(&args[..4]).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["extra"])).is_err());
        let verify = Cli::try_parse_from(["checklist", "credentials", "verify"]).unwrap();
        assert!(matches!(
            verify.command,
            Command::Credentials(Credentials::Verify)
        ));
    }
}
