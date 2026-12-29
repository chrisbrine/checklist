//! Host configuration: `/etc/checklist-container-host/config.json` (root, mode 0600).
use crate::admission::ProviderKind;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

const MAX_ISSUERS: usize = 16;
pub(crate) const MAX_WORKSPACES: usize = 128;
const WORKSPACE_ROOT: &str = "/workspaces/";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: PathBuf,
    pub shim_path: PathBuf,
    pub(crate) shim_sha256: String,
    #[serde(default)]
    pub(crate) previous_shim: Option<PreviousShim>,
    pub uid: u32,
    pub gid: u32,
    #[serde(default = "default_t3_container")]
    pub t3_container: String,
    pub providers: Vec<ProviderPath>,
    pub issuers: Vec<Issuer>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviousShim {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPath {
    pub path: String,
    pub kind: ProviderKind,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issuer {
    pub name: String,
    pub container: String,
    pub provider: ProviderKind,
    pub workspaces: Vec<String>,
    #[serde(default)]
    pub(crate) codex_shared_app_server: bool,
}
impl Config {
    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?).map_err(invalid)?;
        config.check()?;
        Ok(config)
    }
    fn check(&self) -> io::Result<()> {
        (self.host_valid() && self.issuers_valid())
            .then_some(())
            .ok_or_else(|| invalid("container host configuration is not valid"))
    }
    fn host_valid(&self) -> bool {
        let prev_ok = self.previous_shim.as_ref().is_none_or(|p| {
            p.path.is_absolute() && p.path != self.shim_path && is_sha256(&p.sha256)
        });
        self.socket.is_absolute()
            && self.shim_path.is_absolute()
            && is_sha256(&self.shim_sha256)
            && prev_ok
            && self.uid != 0
            && self.gid != 0
            && container_name(&self.t3_container)
            && !self.providers.is_empty()
            && self.providers.iter().all(|p| p.path.starts_with('/'))
    }
    fn issuers_valid(&self) -> bool {
        let pairs: BTreeSet<_> = self
            .issuers
            .iter()
            .map(|i| (i.container.as_str(), i.provider))
            .collect();
        let names: BTreeSet<_> = self.issuers.iter().map(|i| &i.name).collect();
        let n = self.issuers.len();
        (1..=MAX_ISSUERS).contains(&n)
            && pairs.len() == n
            && names.len() == n
            && self.issuers.iter().all(Issuer::valid)
    }
    pub fn shims(&self) -> impl Iterator<Item = (&Path, &str)> {
        let prev = self
            .previous_shim
            .iter()
            .map(|s| (s.path.as_path(), s.sha256.as_str()));
        std::iter::once((self.shim_path.as_path(), self.shim_sha256.as_str())).chain(prev)
    }
    pub fn containers(&self) -> BTreeSet<&str> {
        self.issuers.iter().map(|i| i.container.as_str()).collect()
    }
    pub fn issuer(&self, container: &str, provider: ProviderKind) -> Option<&Issuer> {
        self.container_issuers(container)
            .find(|i| i.provider == provider)
    }
    pub(crate) fn container_issuers(&self, container: &str) -> impl Iterator<Item = &Issuer> {
        self.issuers
            .iter()
            .filter(move |i| i.container == container)
    }
    pub fn provider_paths(&self) -> Vec<(&str, ProviderKind)> {
        self.providers
            .iter()
            .map(|p| (p.path.as_str(), p.kind))
            .collect()
    }
}
impl Issuer {
    fn valid(&self) -> bool {
        path_component(&self.name)
            && !self.container.is_empty()
            && (!self.codex_shared_app_server || self.provider == ProviderKind::Codex)
            && self.workspaces.len() <= MAX_WORKSPACES
            && self.workspaces.iter().all(|p| workspace_path(p))
    }
}
fn default_t3_container() -> String {
    "t3code".to_owned()
}
fn container_name(name: &str) -> bool {
    path_component(name) && !name.starts_with('-')
}
fn path_component(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn workspace_path(path: &str) -> bool {
    path.strip_prefix(WORKSPACE_ROOT).is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('/')
                .all(|p| !p.is_empty() && p != "." && p != "..")
    })
}
fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
#[cfg(test)]
mod tests;
