use axum::http::uri::Authority;
use checklist_store_runtime::production::BackupSchedule;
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
    backup_interval_hours: Option<u16>,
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

impl Default for Settings {
    fn default() -> Self {
        Self {
            profile: Profile::Tls,
            listen_addr: ([127, 0, 0, 1], 8080).into(),
            operator_listen_addr: ([127, 0, 0, 1], 8081).into(),
            authority: None,
            tls_certificate_file: None,
            tls_key_file: None,
            database_url_file: None,
            migration_database_url_file: None,
            database_ca_file: None,
            s3_endpoint: None,
            s3_ca_file: None,
            s3_bucket: "checklist-managed".into(),
            s3_region: "us-east-1".into(),
            s3_access_key_file: None,
            s3_secret_key_file: None,
            private_compose_dependencies: false,
            migrate_on_start: false,
            origin: None,
            server_id: None,
            store_incarnation: None,
            identity_key_file: None,
            admission_key_file: None,
            cursor_key_file: None,
            key_version: 1,
            work_dir: None,
            t3_origin: None,
            transfer_origin: None,
            transfer_profile_sha256: None,
            transfer_qualification_file: None,
            s3_export_bucket: "checklist-exports".into(),
            backup_root: None,
            backup_age_identity_file: None,
            backup_pg_dump: None,
            backup_pg_service_file: None,
            backup_interval_hours: None,
        }
    }
}

impl Settings {
    pub(super) fn load() -> Result<Self, &'static str> {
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
        settings.validate()?;
        settings.backup_schedule()?;
        Ok(settings)
    }

    /// The API server admits a scheduled verified backup at this interval.
    pub(super) fn backup_schedule(&self) -> Result<Option<BackupSchedule>, &'static str> {
        self.backup_interval_hours
            .map(|hours| {
                BackupSchedule::every_hours(hours).ok_or("backup interval must be 1 to 168 hours")
            })
            .transpose()
    }

    fn validate(&self) -> Result<(), &'static str> {
        if !self.operator_listen_addr.ip().is_loopback() {
            return Err("operator listener must bind to loopback");
        }
        if self.profile != Profile::Tls && !self.listen_addr.ip().is_loopback() {
            return Err("plaintext listener must bind to loopback");
        }
        if self.profile != Profile::LocalHttp && self.authority.is_none() {
            return Err("client authority is required");
        }
        if self.profile == Profile::Tls
            && (self.tls_certificate_file.is_none() || self.tls_key_file.is_none())
        {
            return Err("TLS certificate and key files are required");
        }
        if self.profile != Profile::Tls
            && (self.tls_certificate_file.is_some() || self.tls_key_file.is_some())
        {
            return Err("TLS files require the TLS listener profile");
        }
        let keys = [
            &self.identity_key_file,
            &self.admission_key_file,
            &self.cursor_key_file,
        ];
        if keys.iter().any(|file| file.is_some()) && !keys.iter().all(|file| file.is_some())
            || self.server_id.is_some() != self.store_incarnation.is_some()
            || self.key_version < 1
        {
            return Err("incomplete application identity settings");
        }
        if self
            .work_dir
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err("application work directory must be absolute");
        }
        Ok(())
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
    url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    })
}

pub(super) fn read_secret(
    path: &Option<PathBuf>,
    error: &'static str,
) -> Result<String, &'static str> {
    let path = path.as_deref().ok_or(error)?;
    let mut secret = read_text(path, SECRET_BYTES, true).map_err(|_| error)?;
    if secret.ends_with('\n') {
        secret.pop();
        if secret.ends_with('\r') {
            secret.pop();
        }
    }
    if secret.is_empty() || secret.chars().any(char::is_control) {
        return Err(error);
    }
    Ok(secret)
}

fn read_text(path: &Path, cap: usize, private: bool) -> Result<String, std::io::Error> {
    String::from_utf8(read_file(path, cap, private)?)
        .map_err(|_| std::io::Error::other("invalid UTF-8"))
}

pub(super) fn read_protected_file(path: &Path, cap: usize) -> Option<Vec<u8>> {
    if !path.is_absolute() {
        return None;
    }
    let path = fs::canonicalize(path).ok()?;
    // The service user must not be able to replace the file or an ancestor.
    if !path.ancestors().all(|ancestor| {
        fs::symlink_metadata(ancestor).is_ok_and(|metadata| {
            (metadata.is_file() || metadata.is_dir())
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0
        })
    }) {
        return None;
    }
    read_file(&path, cap, false).ok()
}

pub(super) fn read_file(path: &Path, cap: usize, private: bool) -> std::io::Result<Vec<u8>> {
    if !path.metadata()?.is_file() {
        return Err(std::io::Error::other("expected a regular file"));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > cap as u64 {
        return Err(std::io::Error::other(
            "file exceeds limit or is not regular",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if private && metadata.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::other(
                "secret file permissions are too broad",
            ));
        }
    }
    let mut bytes = Vec::new();
    file.take((cap + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(std::io::Error::other("file exceeds limit"));
    }
    Ok(bytes)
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

    #[test]
    fn backup_interval_is_optional_and_bounded() {
        let parse = |toml: &str| {
            Figment::new()
                .merge(Toml::string(toml))
                .extract::<Settings>()
                .unwrap()
                .backup_schedule()
        };
        assert_eq!(parse(""), Ok(None));
        assert_eq!(
            parse("backup_interval_hours = 24"),
            Ok(BackupSchedule::every_hours(24))
        );
        assert!(parse("backup_interval_hours = 0").is_err());
        assert!(parse("backup_interval_hours = 169").is_err());
    }
}
