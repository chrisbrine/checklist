//! Process configuration, CLI arguments and private file loading for `checklist-integration-edge`.

use std::fs::{self, File};
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use clap::Parser;
use uuid::Uuid;

use crate::error::KeyFileError;

/// Maximum private secret/key file size (16 KiB).
pub const MAX_SECRET_FILE_BYTES: usize = 16 * 1024;
/// Maximum PEM certificate bundle file size (2 MiB).
pub const MAX_PEM_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Command-line flags for the `checklist-integration-edge` executable.
#[derive(Clone, Debug, Parser)]
#[command(
    name = "checklist-integration-edge",
    about = "Isolated external-integration credential custody and egress edge"
)]
pub struct CliArgs {
    #[arg(long)]
    pub version: bool,
    #[arg(long)]
    pub probe_health: Option<String>,
    #[arg(long)]
    listen: Option<SocketAddr>,
    #[arg(long)]
    server_id: Option<Uuid>,
    #[arg(long)]
    store_incarnation: Option<Uuid>,
    #[arg(long)]
    integration_key_file: Option<PathBuf>,
    #[arg(long)]
    pub bridge_secret_file: Option<PathBuf>,
    #[arg(long)]
    tls_cert_file: Option<PathBuf>,
    #[arg(long)]
    tls_key_file: Option<PathBuf>,
    #[arg(long)]
    public_ca_bundle_file: Option<PathBuf>,
    #[arg(long)]
    pub fleet_ca_file: Option<PathBuf>,
    #[arg(long)]
    vault_base_url: Option<String>,
    #[arg(long)]
    vault_token_file: Option<PathBuf>,
    #[arg(long)]
    gitea_host: Option<String>,
    #[arg(long)]
    gitea_ip: Option<IpAddr>,
    #[arg(long)]
    gitea_port: Option<u16>,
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
        let (integration_key_file, bridge_secret_file) = parse_required_secret_paths(args)?;
        let tls = parse_tls_paths(
            &env_path(&args.tls_cert_file, "TLS_CERT_FILE"),
            &env_path(&args.tls_key_file, "TLS_KEY_FILE"),
        )?;
        if tls.is_none() && !listen.ip().is_loopback() {
            return Err("non-loopback edge listener requires TLS certificate and key files");
        }
        let fleet_ca = env_path(&args.fleet_ca_file, "FLEET_CA_FILE");
        let (vault, pinned_gitea) = parse_optional_endpoints(args, &fleet_ca)?;
        Ok(Self {
            listen,
            server_id,
            store_incarnation,
            integration_key_file,
            bridge_secret_file,
            tls,
            public_ca_bundle_file: env_path(&args.public_ca_bundle_file, "PUBLIC_CA_FILE"),
            fleet_ca_file: fleet_ca,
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

fn parse_required_secret_paths(args: &CliArgs) -> Result<(PathBuf, PathBuf), &'static str> {
    let key = env_path(&args.integration_key_file, "KEY_FILE")
        .ok_or("--integration-key-file is required")?;
    let bridge = env_path(&args.bridge_secret_file, "BRIDGE_SECRET_FILE")
        .ok_or("--bridge-secret-file is required")?;
    Ok((key, bridge))
}

fn parse_optional_endpoints(
    args: &CliArgs,
    fleet_ca: &Option<PathBuf>,
) -> Result<(Option<VaultClientConfig>, Option<PinnedGiteaTarget>), &'static str> {
    let vault = parse_vault_config(
        &env_str(&args.vault_base_url, "VAULT_URL"),
        &env_path(&args.vault_token_file, "VAULT_TOKEN_FILE"),
        fleet_ca,
    )?;
    let pinned_gitea = parse_pinned_gitea(
        &env_str(&args.gitea_host, "GITEA_HOST"),
        env_parse(args.gitea_ip, "GITEA_IP")?,
        env_parse(args.gitea_port, "GITEA_PORT")?.unwrap_or(443),
    )?;
    Ok((vault, pinned_gitea))
}

fn env_parse<T: std::str::FromStr>(
    cli: Option<T>,
    suffix: &str,
) -> Result<Option<T>, &'static str> {
    if let Some(val) = cli {
        return Ok(Some(val));
    }
    match std::env::var(format!("CHECKLIST_INTEGRATION_EDGE_{suffix}")) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<T>()
            .map(Some)
            .map_err(|_| "invalid environment configuration value"),
        _ => Ok(None),
    }
}

fn env_path(cli: &Option<PathBuf>, suffix: &str) -> Option<PathBuf> {
    cli.clone().or_else(|| {
        std::env::var_os(format!("CHECKLIST_INTEGRATION_EDGE_{suffix}"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

fn env_str(cli: &Option<String>, suffix: &str) -> Option<String> {
    cli.clone().or_else(|| {
        std::env::var(format!("CHECKLIST_INTEGRATION_EDGE_{suffix}"))
            .ok()
            .filter(|v| !v.trim().is_empty())
    })
}

fn parse_tls_paths(
    cert: &Option<PathBuf>,
    key: &Option<PathBuf>,
) -> Result<Option<TlsPaths>, &'static str> {
    match (cert, key) {
        (Some(c), Some(k)) => Ok(Some(TlsPaths {
            cert_file: c.clone(),
            key_file: k.clone(),
        })),
        (None, None) => Ok(None),
        _ => Err("--tls-cert-file and --tls-key-file must be supplied together"),
    }
}

fn parse_vault_config(
    base_url: &Option<String>,
    token_file: &Option<PathBuf>,
    fleet_ca_file: &Option<PathBuf>,
) -> Result<Option<VaultClientConfig>, &'static str> {
    match (base_url, token_file) {
        (Some(url), Some(token)) => Ok(Some(VaultClientConfig {
            base_url: url.clone(),
            token_file: token.clone(),
            fleet_ca_file: fleet_ca_file.clone(),
        })),
        (None, None) => Ok(None),
        _ => Err("--vault-base-url and --vault-token-file must be supplied together"),
    }
}

fn parse_pinned_gitea(
    host: &Option<String>,
    ip: Option<IpAddr>,
    port: u16,
) -> Result<Option<PinnedGiteaTarget>, &'static str> {
    match (host, ip) {
        (Some(h), Some(ip)) if !h.trim().is_empty() && port != 0 => Ok(Some(PinnedGiteaTarget {
            host: h.trim().to_ascii_lowercase(),
            ip,
            port,
        })),
        (Some(_), Some(_)) => Err("pinned Gitea host and nonzero port are required"),
        (None, None) => Ok(None),
        _ => Err("--gitea-host and --gitea-ip must be supplied together"),
    }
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
    require_private_mode: bool,
) -> Result<Vec<u8>, KeyFileError> {
    let link_meta = fs::symlink_metadata(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            KeyFileError::Missing
        } else {
            KeyFileError::Io
        }
    })?;
    if !link_meta.file_type().is_file() {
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
    check_private_permissions(&meta, require_private_mode)?;
    let mut bytes = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| KeyFileError::Io)?;
    if bytes.len() > max_bytes {
        return Err(KeyFileError::TooLarge);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn check_private_permissions(
    meta: &fs::Metadata,
    require_private: bool,
) -> Result<(), KeyFileError> {
    use std::os::unix::fs::PermissionsExt;
    if require_private && meta.permissions().mode() & 0o077 != 0 {
        return Err(KeyFileError::PermissionsTooBroad);
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private_permissions(
    _meta: &fs::Metadata,
    _require_private: bool,
) -> Result<(), KeyFileError> {
    Ok(())
}
