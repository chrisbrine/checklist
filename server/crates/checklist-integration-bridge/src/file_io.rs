//! Private file reading helpers shared by `checklist-integration-edge`.

use std::fs::{self, File};
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use crate::error::KeyFileError;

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

fn env_nonempty(suffix: &str) -> Option<String> {
    std::env::var(format!("CHECKLIST_INTEGRATION_EDGE_{suffix}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

pub fn env_parse<T: std::str::FromStr>(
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

pub fn env_opt<T: Clone + From<String>>(cli: Option<&T>, suffix: &str) -> Option<T> {
    cli.cloned().or_else(|| env_nonempty(suffix).map(T::from))
}

pub fn opt_pair<A: Clone, B: Clone>(
    a: Option<&A>,
    b: Option<&B>,
    err: &'static str,
) -> Result<Option<(A, B)>, &'static str> {
    match (a, b) {
        (Some(a), Some(b)) => Ok(Some((a.clone(), b.clone()))),
        (None, None) => Ok(None),
        _ => Err(err),
    }
}

pub fn parse_pinned_gitea(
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

/// Maximum private secret/key file size (16 KiB).
pub const MAX_SECRET_FILE_BYTES: usize = 16 * 1024;
/// Maximum PEM certificate bundle file size (2 MiB).
pub const MAX_PEM_FILE_BYTES: usize = 2 * 1024 * 1024;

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
