//! Process configuration, CLI arguments and private file loading for `checklist-integration-edge`.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use uuid::Uuid;

pub use checklist_integration_bridge::file_io::{
    MAX_PEM_FILE_BYTES, MAX_SECRET_FILE_BYTES, PinnedGiteaTarget, TlsPaths, VaultClientConfig,
    read_private_file, read_public_pem_file,
};
use checklist_integration_bridge::file_io::{env_opt, env_parse, opt_pair, parse_pinned_gitea};

/// Command-line flags for the `checklist-integration-edge` executable.
#[derive(Clone, Debug)]
pub struct CliArgs {
    pub version: bool,
    pub probe_health: Option<String>,
    listen: Option<SocketAddr>,
    operator_listen: Option<SocketAddr>,
    server_id: Option<Uuid>,
    store_incarnation: Option<Uuid>,
    integration_key_file: Option<PathBuf>,
    pub bridge_secret_file: Option<PathBuf>,
    tls_cert_file: Option<PathBuf>,
    tls_key_file: Option<PathBuf>,
    public_ca_bundle_file: Option<PathBuf>,
    pub fleet_ca_file: Option<PathBuf>,
    vault_base_url: Option<String>,
    vault_token_file: Option<PathBuf>,
    gitea_host: Option<String>,
    gitea_ip: Option<IpAddr>,
    gitea_port: Option<u16>,
}

impl CliArgs {
    pub fn parse() -> Self {
        Self::from_matches(Self::command().get_matches())
    }

    #[cfg(test)]
    pub(crate) fn parse_from_test<I, T>(args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        Self::from_matches(Self::command().try_get_matches_from(args).unwrap())
    }

    fn command() -> Command {
        let mut cmd = Command::new("checklist-integration-edge")
            .about("Isolated external-integration credential custody and egress edge")
            .arg(
                Arg::new("version")
                    .long("version")
                    .action(ArgAction::SetTrue),
            )
            .arg(typed_arg("listen", value_parser!(SocketAddr)))
            .arg(typed_arg("operator-listen", value_parser!(SocketAddr)))
            .arg(typed_arg("gitea-ip", value_parser!(IpAddr)))
            .arg(typed_arg("gitea-port", value_parser!(u16)));
        for name in ["probe-health", "vault-base-url", "gitea-host"] {
            cmd = cmd.arg(typed_arg(name, value_parser!(String)));
        }
        for name in ["server-id", "store-incarnation"] {
            cmd = cmd.arg(typed_arg(name, value_parser!(Uuid)));
        }
        for name in [
            "integration-key-file",
            "bridge-secret-file",
            "tls-cert-file",
            "tls-key-file",
            "public-ca-bundle-file",
            "fleet-ca-file",
            "vault-token-file",
        ] {
            cmd = cmd.arg(typed_arg(name, value_parser!(PathBuf)));
        }
        cmd
    }

    fn from_matches(mut m: ArgMatches) -> Self {
        Self {
            version: m.get_flag("version"),
            probe_health: m.remove_one("probe-health"),
            listen: m.remove_one("listen"),
            operator_listen: m.remove_one("operator-listen"),
            server_id: m.remove_one("server-id"),
            store_incarnation: m.remove_one("store-incarnation"),
            integration_key_file: m.remove_one("integration-key-file"),
            bridge_secret_file: m.remove_one("bridge-secret-file"),
            tls_cert_file: m.remove_one("tls-cert-file"),
            tls_key_file: m.remove_one("tls-key-file"),
            public_ca_bundle_file: m.remove_one("public-ca-bundle-file"),
            fleet_ca_file: m.remove_one("fleet-ca-file"),
            vault_base_url: m.remove_one("vault-base-url"),
            vault_token_file: m.remove_one("vault-token-file"),
            gitea_host: m.remove_one("gitea-host"),
            gitea_ip: m.remove_one("gitea-ip"),
            gitea_port: m.remove_one("gitea-port"),
        }
    }
}

fn typed_arg(name: &'static str, parser: impl Into<clap::builder::ValueParser>) -> Arg {
    Arg::new(name).long(name).value_parser(parser)
}

/// Validated runtime configuration for `checklist-integration-edge`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EdgeConfig {
    pub listen: SocketAddr,
    pub operator_listen: Option<SocketAddr>,
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub integration_key_file: PathBuf,
    pub bridge_secret_file: PathBuf,
    pub tls: Option<TlsPaths>,
    pub public_ca_bundle_file: Option<PathBuf>,
    pub fleet_ca_file: Option<PathBuf>,
    pub vault: Option<VaultClientConfig>,
    pub pinned_gitea: Option<PinnedGiteaTarget>,
}

impl EdgeConfig {
    /// Validate parsed CLI arguments (falling back to `CHECKLIST_INTEGRATION_EDGE_*` env vars).
    pub fn from_cli(args: &CliArgs) -> Result<Self, &'static str> {
        let (listen, server_id, store_incarnation) = parse_identity_args(args)?;
        let integration_key_file = env_opt(args.integration_key_file.as_ref(), "KEY_FILE")
            .ok_or("--integration-key-file is required")?;
        let bridge_secret_file = env_opt(args.bridge_secret_file.as_ref(), "BRIDGE_SECRET_FILE")
            .ok_or("--bridge-secret-file is required")?;
        let tls = opt_pair(
            env_opt(args.tls_cert_file.as_ref(), "TLS_CERT_FILE").as_ref(),
            env_opt(args.tls_key_file.as_ref(), "TLS_KEY_FILE").as_ref(),
            "--tls-cert-file and --tls-key-file must be supplied together",
        )?
        .map(|(cert_file, key_file)| TlsPaths {
            cert_file,
            key_file,
        });
        if tls.is_none() && !listen.ip().is_loopback() {
            return Err("non-loopback edge listener requires TLS certificate and key files");
        }
        let operator_listen = env_parse(args.operator_listen, "OPERATOR_LISTEN")?;
        if operator_listen.is_some_and(|addr| !addr.ip().is_loopback()) {
            return Err("operator listener must bind to loopback");
        }
        let fleet_ca_file = env_opt(args.fleet_ca_file.as_ref(), "FLEET_CA_FILE");
        let (vault, pinned_gitea) = parse_optional_endpoints(args, &fleet_ca_file)?;
        Ok(Self {
            listen,
            operator_listen,
            server_id,
            store_incarnation,
            integration_key_file,
            bridge_secret_file,
            tls,
            public_ca_bundle_file: env_opt(args.public_ca_bundle_file.as_ref(), "PUBLIC_CA_FILE"),
            fleet_ca_file,
            vault,
            pinned_gitea,
        })
    }
}

fn parse_identity_args(args: &CliArgs) -> Result<(SocketAddr, Uuid, Uuid), &'static str> {
    let listen = env_parse(args.listen, "LISTEN")?
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8444)));
    let server_id = env_parse(args.server_id, "SERVER_ID")?.ok_or("--server-id is required")?;
    let store_incarnation = env_parse(args.store_incarnation, "STORE_INCARNATION")?
        .ok_or("--store-incarnation is required")?;
    Ok((listen, server_id, store_incarnation))
}

fn parse_optional_endpoints(
    args: &CliArgs,
    fleet_ca: &Option<PathBuf>,
) -> Result<(Option<VaultClientConfig>, Option<PinnedGiteaTarget>), &'static str> {
    let vault = opt_pair(
        env_opt(args.vault_base_url.as_ref(), "VAULT_URL").as_ref(),
        env_opt(args.vault_token_file.as_ref(), "VAULT_TOKEN_FILE").as_ref(),
        "--vault-base-url and --vault-token-file must be supplied together",
    )?
    .map(|(base_url, token_file)| VaultClientConfig {
        base_url,
        token_file,
        fleet_ca_file: fleet_ca.clone(),
    });
    let gitea_port = env_parse(args.gitea_port, "GITEA_PORT")?.unwrap_or(443);
    let pinned_gitea = opt_pair(
        env_opt(args.gitea_host.as_ref(), "GITEA_HOST").as_ref(),
        env_parse(args.gitea_ip, "GITEA_IP")?.as_ref(),
        "--gitea-host and --gitea-ip must be supplied together",
    )?
    .map(|(h, ip)| parse_pinned_gitea(&h, ip, gitea_port))
    .transpose()?;
    Ok((vault, pinned_gitea))
}
