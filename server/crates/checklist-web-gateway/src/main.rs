#[cfg(test)]
mod tests;

mod admission;
mod config;
mod identity;
mod private;
mod proxy;
mod sessions;
mod stream;
mod transport;
mod upstream;
mod wire;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

use crate::{
    config::Config,
    identity::{Approval, Identity},
    private::Volume,
    upstream::Upstream,
};

struct Args {
    config: PathBuf,
    pair: bool,
    pair_file: Option<PathBuf>,
    print_fingerprint: bool,
}

impl Args {
    fn command() -> Command {
        Command::new("checklist-web-gateway")
            .about("Private Checklist browser gateway")
            .arg(
                Arg::new("config")
                    .long("config")
                    .value_name("TOML")
                    .value_parser(value_parser!(PathBuf))
                    .required(true),
            )
            .arg(
                Arg::new("pair")
                    .long("pair")
                    .action(ArgAction::SetTrue)
                    .conflicts_with("print-fingerprint")
                    .help("Pair using private JSON input, defaulting to non-terminal stdin"),
            )
            .arg(
                Arg::new("pair-file")
                    .long("pair-file")
                    .value_name("PRIVATE_JSON")
                    .value_parser(value_parser!(PathBuf))
                    .requires("pair"),
            )
            .arg(
                Arg::new("print-fingerprint")
                    .long("print-fingerprint")
                    .action(ArgAction::SetTrue)
                    .help("Provision the signing key and print its SEC1 SHA-256 fingerprint"),
            )
    }

    fn matches(mut matches: ArgMatches) -> Self {
        Self {
            config: matches
                .remove_one("config")
                .expect("required configuration path"),
            pair: matches.get_flag("pair"),
            pair_file: matches.remove_one("pair-file"),
            print_fingerprint: matches.get_flag("print-fingerprint"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Failure(&'static str);

type Result<T, E = Failure> = std::result::Result<T, E>;

#[cfg(not(test))]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    use clap::error::ErrorKind;
    use std::process::ExitCode;
    use tracing_subscriber::filter::Targets;

    let args = match Args::command().try_get_matches() {
        Ok(matches) => Args::matches(matches),
        Err(error) if error.kind() == ErrorKind::DisplayHelp => {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(_) => {
            eprintln!("invalid gateway arguments. Run --help.");
            return ExitCode::FAILURE;
        }
    };
    // Restrict dependency diagnostics even when a verbose environment is inherited.
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_level(false)
        .with_target(false)
        .without_time()
        .with_env_filter(
            Targets::new()
                .with_target("checklist_web_gateway", tracing::Level::INFO)
                .to_string(),
        )
        .init();
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(message)) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<()> {
    let config = Config::load(&args.config)?;
    let volume = Volume::open(&config.state_dir)?;
    if args.print_fingerprint {
        println!("{}", Identity::provision(&volume)?);
        return Ok(());
    }
    let api = Upstream::new(&config)?;
    if args.pair {
        return Identity::pair(&volume, &config, &api, approval(args.pair_file)?).await;
    }
    let edge = admission::edge_token(&config)?;
    let identity = Identity::load(volume, &config, &api)?;
    transport::serve(proxy::Gateway::new(config, edge, api, identity)?).await
}

fn approval(file: Option<PathBuf>) -> Result<Approval> {
    let bytes = if let Some(path) = file {
        let file = private::open_private(&path)?.ok_or(Failure("missing private pairing input"))?;
        private::read_bounded(file, 1024)?
    } else {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err(Failure(
                "supply pairing input through a private file or non-terminal stdin",
            ));
        }
        private::read_bounded(stdin.lock(), 1024)?
    };
    wire::decode(&bytes)
}

// Compile the browser contract directly so request admission has no server dependency.
#[path = "../../checklist-web-core/src/protocol/mod.rs"]
pub mod browser_protocol;
