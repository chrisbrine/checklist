mod browser;
mod defaults;
mod worker;
use axum::http::uri::Authority;
use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use reqwest::Url;
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io::Read,
    net::{IpAddr, SocketAddr},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
const CONFIG_BYTES: usize = 64 * 1024;
const SECRET_BYTES: usize = 16 * 1024;
pub(super) const PEM_BYTES: usize = 1024 * 1024;
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Profile {
    #[default]
    Tls,
    LocalHttp,
    PrivateProxy,
}
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    pub profile: Profile,
    pub listen_addr: SocketAddr,
    pub operator_listen_addr: SocketAddr,
    pub web_gateway_peer: Option<IpAddr>,
    pub web_server_addr: Option<IpAddr>,
    pub browser_admin_socket: Option<PathBuf>,
    pub browser_web_origin: String,
    pub browser_m4_enabled: bool,
    pub authority: Option<AuthoritySetting>,
    pub tls_certificate_file: Option<PathBuf>,
    pub tls_key_file: Option<PathBuf>,
    pub database_url_file: Option<PathBuf>,
    migration_database_url_file: Option<PathBuf>,
    pub database_ca_file: Option<PathBuf>,
    s3_endpoint: Option<String>,
    pub s3_ca_file: Option<PathBuf>,
    pub s3_bucket: String,
    pub s3_region: String,
    pub s3_access_key_file: Option<PathBuf>,
    pub s3_secret_key_file: Option<PathBuf>,
    private_compose_dependencies: bool,
    pub migrate_on_start: bool,
    pub origin: Option<String>,
    pub server_id: Option<uuid::Uuid>,
    pub store_incarnation: Option<uuid::Uuid>,
    pub identity_key_file: Option<PathBuf>,
    pub admission_key_file: Option<PathBuf>,
    pub cursor_key_file: Option<PathBuf>,
    pub key_version: i32,
    pub work_dir: Option<PathBuf>,
    pub t3_origin: Option<String>,
    pub transfer_origin: Option<String>,
    pub transfer_profile_sha256: Option<String>,
    pub transfer_qualification_file: Option<PathBuf>,
    pub s3_export_bucket: String,
    pub backup_root: Option<PathBuf>,
    pub backup_age_identity_file: Option<PathBuf>,
    pub backup_pg_dump: Option<PathBuf>,
    pub backup_pg_service_file: Option<PathBuf>,
    pub backup_wal_state_dir: Option<PathBuf>,
    backup_interval_hours: Option<u16>,
    /// Send the notes of the work health check. Without it the check only keeps its state.
    work_health_notes: bool,
    pub jemalloc_profiling: bool,
    pub jemalloc_profile_dir: Option<PathBuf>,
}
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct AuthoritySetting(pub Authority);
impl TryFrom<String> for AuthoritySetting {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let authority: Authority = value.parse().map_err(|_| "invalid client authority")?;
        if value.contains('@')
            || authority.host().is_empty()
            || authority.port().is_some_and(|port| port.as_u16() == 0)
            || authority.as_str().ends_with(':')
        {
            return Err("invalid client authority");
        }
        Ok(Self(authority))
    }
}
impl Settings {
    pub(super) fn load() -> Result<Self, &'static str> {
        let settings = Self::read_config()?;
        settings.validate()?;
        Ok(settings)
    }
    fn read_config() -> Result<Self, &'static str> {
        let mut config = Figment::new();
        if let Some(path) = env::var_os("CHECKLIST_SERVER_CONFIG") {
            let toml = read_text(Path::new(&path), CONFIG_BYTES, false)
                .map_err(|_| "could not read server configuration file")?;
            config = config.merge(Toml::string(&toml));
        }
        let settings: Self = config
            .merge(Env::prefixed("CHECKLIST_SERVER_").ignore(&["CONFIG"]))
            .extract()
            .map_err(|_| "invalid server configuration")?;
        settings.validate_profiling()?;
        settings.validate_browser()?;
        settings.backup_schedule()?;
        Ok(settings)
    }
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        let req = |ok: bool, msg: &'static str| ok.then_some(()).ok_or(msg);
        let tls_has_any = self.tls_certificate_file.is_some() || self.tls_key_file.is_some();
        let tls_has_both = self.tls_certificate_file.is_some() && self.tls_key_file.is_some();
        let keys = [
            &self.identity_key_file,
            &self.admission_key_file,
            &self.cursor_key_file,
        ];
        req(
            self.operator_listen_addr.ip().is_loopback(),
            "operator listener must bind to loopback",
        )?;
        req(
            self.profile == Profile::Tls || self.listen_addr.ip().is_loopback(),
            "plaintext listener must bind to loopback",
        )?;
        req(
            self.profile == Profile::LocalHttp || self.authority.is_some(),
            "client authority is required",
        )?;
        req(
            self.profile != Profile::Tls || tls_has_both,
            "TLS certificate and key files are required",
        )?;
        req(
            self.profile == Profile::Tls || !tls_has_any,
            "TLS files require the TLS listener profile",
        )?;
        req(
            !(keys.iter().any(|f| f.is_some()) && !keys.iter().all(|f| f.is_some())
                || self.server_id.is_some() != self.store_incarnation.is_some()
                || self.key_version < 1),
            "incomplete application identity settings",
        )?;
        req(
            self.work_dir.as_ref().is_none_or(|p| p.is_absolute()),
            "application work directory must be absolute",
        )
    }
    pub(super) fn database_url(&self) -> Result<Url, &'static str> {
        database_url(&self.database_url_file, "invalid database URL file")
    }
    pub(super) fn migration_database_url(&self) -> Result<Url, &'static str> {
        database_url(
            &self.migration_database_url_file,
            "invalid migration database URL file",
        )
    }
    pub(super) fn object_url(&self) -> Result<Url, &'static str> {
        let url = Url::parse(
            self.s3_endpoint
                .as_deref()
                .ok_or("S3 endpoint is required")?,
        )
        .map_err(|_| "invalid S3 endpoint")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.port() == Some(0)
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("invalid S3 endpoint");
        }
        Ok(url)
    }
    /// Resolve only the intended Compose aliases. Pin the checked address so a
    /// later resolver answer cannot turn a plaintext connection into an external hop.
    pub(super) async fn compose_dependency(
        &self,
        url: &Url,
        name: &str,
        port: u16,
    ) -> Result<Option<SocketAddr>, &'static str> {
        if !self.private_compose_dependencies || url.host_str() != Some(name) {
            return Ok(None);
        }
        let addresses = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::lookup_host((name, port)),
        )
        .await
        .map_err(|_| "private Compose dependency lookup timed out")?
        .map_err(|_| "could not resolve private Compose dependency")?;
        approved_compose_address(addresses).map(Some)
    }
}
fn database_url(file: &Option<PathBuf>, file_error: &'static str) -> Result<Url, &'static str> {
    let secret = read_secret(file, file_error)?;
    let url = Url::parse(&secret).map_err(|_| "invalid database URL")?;
    if !matches!(url.scheme(), "postgres" | "postgresql")
        || url.host().is_none()
        || url.username().is_empty()
        || url.password().is_none_or(str::is_empty)
        || url.path().trim_matches('/').is_empty()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid database URL");
    }
    Ok(url)
}
fn approved_compose_address(
    addresses: impl Iterator<Item = SocketAddr>,
) -> Result<SocketAddr, &'static str> {
    let mut first = None;
    for address in addresses {
        let private = match address.ip() {
            IpAddr::V4(ip) => ip.is_private(),
            IpAddr::V6(ip) => ip.is_unique_local(),
        };
        if !private {
            return Err("Compose dependency must resolve to a private address");
        }
        first.get_or_insert(address);
    }
    first.ok_or("could not resolve private Compose dependency")
}
pub(super) fn numeric_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|a| a.is_loopback())
    })
}
pub(super) fn read_secret(
    path: &Option<PathBuf>,
    error: &'static str,
) -> Result<String, &'static str> {
    let raw = read_text(path.as_deref().ok_or(error)?, SECRET_BYTES, true).map_err(|_| error)?;
    let trimmed = raw.strip_suffix('\n').unwrap_or(&raw);
    let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(error);
    }
    Ok(trimmed.to_owned())
}
fn read_text(path: &Path, cap: usize, private: bool) -> Result<String, std::io::Error> {
    String::from_utf8(read_file(path, cap, private)?)
        .map_err(|_| std::io::Error::other("invalid UTF-8"))
}
pub(super) fn read_protected_file(path: &Path, cap: usize) -> Option<Vec<u8>> {
    let path = path.is_absolute().then(|| fs::canonicalize(path).ok())??;
    // The service user must not be able to replace the file or an ancestor.
    let safe = path.ancestors().all(|a| {
        fs::symlink_metadata(a)
            .is_ok_and(|m| (m.is_file() || m.is_dir()) && m.uid() == 0 && m.mode() & 0o022 == 0)
    });
    safe.then(|| read_file(&path, cap, false).ok()).flatten()
}
pub(super) fn read_file(path: &Path, cap: usize, private: bool) -> std::io::Result<Vec<u8>> {
    let err = std::io::Error::other;
    if !path.metadata()?.is_file() {
        return Err(err("expected a regular file"));
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > cap as u64 {
        return Err(err("file exceeds limit or is not regular"));
    }
    #[cfg(unix)]
    if private && std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0 {
        return Err(err("secret file permissions are too broad"));
    }
    let mut bytes = Vec::new();
    file.take((cap + 1) as u64).read_to_end(&mut bytes)?;
    (bytes.len() <= cap)
        .then_some(bytes)
        .ok_or_else(|| err("file exceeds limit"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compose_dependencies_pin_private_addresses_and_refuse_mixed_answers() {
        let internal: SocketAddr = "172.23.0.5:5432".parse().unwrap();
        let ula: SocketAddr = "[fd00::5]:5432".parse().unwrap();
        let external: SocketAddr = "198.51.100.5:5432".parse().unwrap();
        assert_eq!(
            approved_compose_address([internal, ula].into_iter()),
            Ok(internal)
        );
        assert!(approved_compose_address([internal, external].into_iter()).is_err());
        assert!(approved_compose_address([].into_iter()).is_err());
    }
}
