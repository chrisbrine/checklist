//! Host configuration: `/etc/checklist-container-host/config.json` (root, mode 0600).
//!
//! The file names the socket, the pinned shim, the container user, the provider
//! executables and one machine issuer for each container and provider.

use crate::admission::ProviderKind;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

const MAX_ISSUERS: usize = 16;
const MAX_WORKSPACES: usize = 32;
const WORKSPACE_ROOT: &str = "/workspaces/";

/// The host configuration file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The listening socket on the host.
    pub socket: PathBuf,
    /// The root-owned shim executable on the host.
    pub shim_path: PathBuf,
    /// The pinned SHA-256 of the shim executable, lowercase hex.
    pub shim_sha256: String,
    /// The container user ID.
    pub uid: u32,
    /// The container group ID.
    pub gid: u32,
    /// Provider executable paths inside the containers.
    pub providers: Vec<ProviderPath>,
    /// One machine issuer for each container and provider.
    pub issuers: Vec<Issuer>,
}

/// One provider executable path inside the containers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPath {
    /// The realpath of the executable as the container sees it.
    pub path: String,
    /// The provider that the executable runs.
    pub kind: ProviderKind,
}

/// One machine issuer: a container and provider with its approved workspaces.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issuer {
    /// The issuer name, for example `agent-claude-1-claude`.
    pub name: String,
    /// The Docker container name.
    pub container: String,
    /// The provider of this issuer.
    pub provider: ProviderKind,
    /// Approved workspace roots as container paths under `/workspaces`.
    pub workspaces: Vec<String>,
}

impl Config {
    /// Read and check the configuration file.
    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?).map_err(invalid)?;
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> io::Result<()> {
        let pairs: BTreeSet<_> = self
            .issuers
            .iter()
            .map(|issuer| (issuer.container.as_str(), issuer.provider))
            .collect();
        let names: BTreeSet<_> = self.issuers.iter().map(|issuer| &issuer.name).collect();
        let valid = self.socket.is_absolute()
            && self.shim_path.is_absolute()
            && self.shim_sha256.len() == 64
            && self
                .shim_sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && self.uid != 0
            && self.gid != 0
            && !self.providers.is_empty()
            && self
                .providers
                .iter()
                .all(|provider| provider.path.starts_with('/'))
            && (1..=MAX_ISSUERS).contains(&self.issuers.len())
            && pairs.len() == self.issuers.len()
            && names.len() == self.issuers.len()
            && self.issuers.iter().all(Issuer::valid);
        valid
            .then_some(())
            .ok_or_else(|| invalid("container host configuration is not valid"))
    }

    /// The configured container names, each once.
    pub fn containers(&self) -> BTreeSet<&str> {
        self.issuers
            .iter()
            .map(|issuer| issuer.container.as_str())
            .collect()
    }

    /// The issuer for `container` and `provider`, if the owner approved one.
    pub fn issuer(&self, container: &str, provider: ProviderKind) -> Option<&Issuer> {
        self.issuers
            .iter()
            .find(|issuer| issuer.container == container && issuer.provider == provider)
    }

    /// Provider paths in the form that admission takes.
    pub fn provider_paths(&self) -> Vec<(&str, ProviderKind)> {
        self.providers
            .iter()
            .map(|provider| (provider.path.as_str(), provider.kind))
            .collect()
    }
}

impl Issuer {
    fn valid(&self) -> bool {
        path_component(&self.name)
            && !self.container.is_empty()
            && (1..=MAX_WORKSPACES).contains(&self.workspaces.len())
            && self.workspaces.iter().all(|path| workspace_path(path))
    }
}

/// An issuer name is one folder name below the state root.
fn path_component(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn workspace_path(path: &str) -> bool {
    path.strip_prefix(WORKSPACE_ROOT).is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
    })
}

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests;
