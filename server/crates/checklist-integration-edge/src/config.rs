//! Process configuration, CLI arguments and private file loading for `checklist-integration-edge`.

use std::fs::{self, File};
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use uuid::Uuid;

use crate::error::KeyFileError;

/// Maximum private secret/key file size (16 KiB).
pub const MAX_SECRET_FILE_BYTES: usize = 16 * 1024;
/// Maximum PEM certificate bundle file size (2 MiB).
pub const MAX_PEM_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Command-line flags for the `checklist-integration-edge` executable.
#[derive(Clone, Debug)]
pub struct CliArgs {
    pub version: bool,
    pub probe_health: Option<String>,
    listen: Option<SocketAddr>,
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

    fn command() -> Command {
        let mut cmd = Command::new("checklist-integration-edge")
            .about("Isolated external-integration credential custody and egress edge")
            .arg(
                Arg::new("version")
                    .long("version")
                    .action(ArgAction::SetTrue),
            )
            .arg(typed_arg("listen", value_parser!(SocketAddr)))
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

/// TLS certificate and private key paths for the private bridge listener.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TlsPaths {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
}

/// Pinned Fleet Gitea target allowed through the egress SSRF guard exclusively for `gitea`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedGiteaTarget {
    pub host: String,
    pub ip: IpAddr,
    pub port: u16,
}

/// Fleet secrets vault client configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultClientConfig {
    pub base_url: String,
    pub token_file: PathBuf,
    pub fleet_ca_file: Option<PathBuf>,
}

/// Validated runtime configuration for `checklist-integration-edge`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EdgeConfig {
    pub listen: SocketAddr,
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
        let integration_key_file = env_opt(&args.integration_key_file, "KEY_FILE")
            .ok_or("--integration-key-file is required")?;
        let bridge_secret_file = env_opt(&args.bridge_secret_file, "BRIDGE_SECRET_FILE")
            .ok_or("--bridge-secret-file is required")?;
        let tls = opt_pair(
            &env_opt(&args.tls_cert_file, "TLS_CERT_FILE"),
            &env_opt(&args.tls_key_file, "TLS_KEY_FILE"),
            "--tls-cert-file and --tls-key-file must be supplied together",
        )?
        .map(|(cert_file, key_file)| TlsPaths {
            cert_file,
            key_file,
        });
        if tls.is_none() && !listen.ip().is_loopback() {
            return Err("non-loopback edge listener requires TLS certificate and key files");
        }
        let fleet_ca_file = env_opt(&args.fleet_ca_file, "FLEET_CA_FILE");
        let (vault, pinned_gitea) = parse_optional_endpoints(args, &fleet_ca_file)?;
        Ok(Self {
            listen,
            server_id,
            store_incarnation,
            integration_key_file,
            bridge_secret_file,
            tls,
            public_ca_bundle_file: env_opt(&args.public_ca_bundle_file, "PUBLIC_CA_FILE"),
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
        &env_opt(&args.vault_base_url, "VAULT_URL"),
        &env_opt(&args.vault_token_file, "VAULT_TOKEN_FILE"),
        "--vault-base-url and --vault-token-file must be supplied together",
    )?
    .map(|(base_url, token_file)| VaultClientConfig {
        base_url,
        token_file,
        fleet_ca_file: fleet_ca.clone(),
    });
    let gitea_port = env_parse(args.gitea_port, "GITEA_PORT")?.unwrap_or(443);
    let pinned_gitea = opt_pair(
        &env_opt(&args.gitea_host, "GITEA_HOST"),
        &env_parse(args.gitea_ip, "GITEA_IP")?,
        "--gitea-host and --gitea-ip must be supplied together",
    )?
    .map(|(h, ip)| parse_pinned_gitea(&h, ip, gitea_port))
    .transpose()?;
    Ok((vault, pinned_gitea))
}

fn env_nonempty(suffix: &str) -> Option<String> {
    std::env::var(format!("CHECKLIST_INTEGRATION_EDGE_{suffix}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn env_parse<T: std::str::FromStr>(
    cli: Option<T>,
    suffix: &str,
) -> Result<Option<T>, &'static str> {
    if let Some(val) = cli {
        return Ok(Some(val));
    }
    env_nonempty(suffix)
        .map(|raw| {
            raw.trim()
                .parse::<T>()
                .map_err(|_| "invalid environment configuration value")
        })
        .transpose()
}

fn env_opt<T: Clone + From<String>>(cli: &Option<T>, suffix: &str) -> Option<T> {
    cli.clone().or_else(|| env_nonempty(suffix).map(T::from))
}

fn opt_pair<A: Clone, B: Clone>(
    a: &Option<A>,
    b: &Option<B>,
    err: &'static str,
) -> Result<Option<(A, B)>, &'static str> {
    match (a, b) {
        (Some(a), Some(b)) => Ok(Some((a.clone(), b.clone()))),
        (None, None) => Ok(None),
        _ => Err(err),
    }
}

fn parse_pinned_gitea(
    host: &str,
    ip: IpAddr,
    port: u16,
) -> Result<PinnedGiteaTarget, &'static str> {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() || port == 0 {
        return Err("pinned Gitea host and nonzero port are required");
    }
    Ok(PinnedGiteaTarget { host, ip, port })
}

/// Read a private secret/key file enforcing regular-file type, size bound and mode 0600 on Unix.
pub fn read_private_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, KeyFileError> {
    read_checked_file(path, max_bytes, true)
}

/// Read a non-secret PEM/CA bundle file enforcing regular-file type and size bound.
pub fn read_public_pem_file(path: &Path) -> Result<Vec<u8>, KeyFileError> {
    read_checked_file(path, MAX_PEM_FILE_BYTES, false)
}

fn read_checked_file(
    path: &Path,
    max_bytes: usize,
    private: bool,
) -> Result<Vec<u8>, KeyFileError> {
    let link = fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => KeyFileError::Missing,
        _ => KeyFileError::Io,
    })?;
    if !link.file_type().is_file() {
        return Err(KeyFileError::NotRegularFile);
    }
    let file = File::open(path).map_err(|_| KeyFileError::Io)?;
    let meta = file.metadata().map_err(|_| KeyFileError::Io)?;
    if !meta.is_file() {
        return Err(KeyFileError::NotRegularFile);
    }
    if meta.len() > max_bytes as u64 {
        return Err(KeyFileError::TooLarge);
    }
    #[cfg(unix)]
    if private && std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0 {
        return Err(KeyFileError::PermissionsTooBroad);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut bytes = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| KeyFileError::Io)?;
    if bytes.len() > max_bytes {
        return Err(KeyFileError::TooLarge);
    }
    Ok(bytes)
}
