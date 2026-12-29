use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use reqwest::Url;
use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use crate::{Failure, Result, wire::canonical_id};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) listen_addr: SocketAddr,
    pub(crate) caddy_peer_ip: IpAddr,
    pub(crate) edge_token_file: PathBuf,
    pub(crate) expected_browser_host: String,
    pub(crate) expected_browser_origin: String,
    pub(crate) expected_login: String,
    /// The Authelia login of the read-only diagnostic probe (CL-692), if any.
    #[serde(default)]
    pub(crate) probe_login: Option<String>,
    #[serde(default)]
    pub(crate) allow_owner_writes: bool,
    #[cfg(feature = "difftest-fixture")]
    pub(crate) fixture_api_origin: Option<String>,
    pub(crate) api_dial_addr: SocketAddr,
    pub(crate) api_sni_host: String,
    pub(crate) api_authority: String,
    pub(crate) api_ca_file: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) issuer_id: String,
    pub(crate) object_server_addr: Option<SocketAddr>,
    pub(crate) object_authority: Option<String>,
    pub(crate) object_ca_path: Option<PathBuf>,
    pub(crate) spool_dir: Option<PathBuf>,
}

#[cfg(test)]
impl Config {
    pub(crate) fn fixture(api_dial_addr: SocketAddr) -> Self {
        Self {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            caddy_peer_ip: "127.0.0.1".parse().unwrap(),
            edge_token_file: PathBuf::new(),
            expected_browser_host: "fixture.test".to_owned(),
            expected_browser_origin: "https://fixture.test".to_owned(),
            expected_login: "fixture".to_owned(),
            probe_login: None,
            allow_owner_writes: false,
            #[cfg(feature = "difftest-fixture")]
            fixture_api_origin: None,
            api_dial_addr,
            api_sni_host: "fixture.internal".to_owned(),
            api_authority: api_dial_addr.to_string(),
            api_ca_file: PathBuf::new(),
            state_dir: PathBuf::new(),
            issuer_id: "fixture-issuer".to_owned(),
            object_server_addr: None,
            object_authority: None,
            object_ca_path: None,
            spool_dir: None,
        }
    }
}

impl Config {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let file =
            std::fs::read_to_string(path).map_err(|_| Failure("cannot read configuration"))?;
        let config: Self = Figment::from(Toml::string(&file))
            .merge(Env::prefixed("CHECKLIST_WEB_GATEWAY_"))
            .extract()
            .map_err(|_| Failure("invalid gateway configuration"))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        self.validate_bridge()?;
        self.objects()?;
        if !browser_host(&self.expected_browser_host)
            || !dns_host(&self.api_sni_host)
            || self.expected_browser_origin != format!("https://{}", self.expected_browser_host)
            || self.api_authority != format!("{}:{}", self.api_sni_host, self.api_dial_addr.port())
        {
            return Err(Failure("invalid configured HTTPS origin"));
        }
        if !self.identity_valid() {
            return Err(Failure("invalid configured browser identity"));
        }
        Ok(())
    }

    /// The owner login and the optional probe login are distinct valid logins.
    pub(crate) fn identity_valid(&self) -> bool {
        canonical_id(&self.issuer_id)
            && login_valid(&self.expected_login)
            && self
                .probe_login
                .as_deref()
                .is_none_or(|probe| login_valid(probe) && probe != self.expected_login)
    }

    pub(crate) fn objects(&self) -> Result<Option<(SocketAddr, &Path, &Path)>> {
        use crate::proxy::OBJECT_AUTHORITY;
        match (
            self.object_server_addr,
            self.object_authority.as_deref(),
            self.object_ca_path.as_deref(),
            self.spool_dir.as_deref(),
        ) {
            (None, None, None, None) => Ok(None),
            (Some(address), Some(OBJECT_AUTHORITY), Some(ca), Some(spool))
                if self.valid_object_ip(address.ip())
                    && address.port() == 9443
                    && spool.is_absolute() =>
            {
                Ok(Some((address, ca, spool)))
            }
            _ => Err(Failure("invalid object transfer configuration")),
        }
    }

    fn valid_object_ip(&self, ip: IpAddr) -> bool {
        #[cfg(feature = "difftest-fixture")]
        if self.fixture_api_origin.is_some() {
            return matches!(ip, IpAddr::V4(v4) if v4.is_loopback());
        }
        bridge_ip(ip)
    }

    fn validate_bridge(&self) -> Result<()> {
        #[cfg(feature = "difftest-fixture")]
        if self.fixture_api_origin.is_some() {
            return self.validate_fixture_bridge();
        }
        if !bridge_ip(self.listen_addr.ip())
            || !bridge_ip(self.caddy_peer_ip)
            || !bridge_ip(self.api_dial_addr.ip())
            || self.caddy_peer_ip == self.listen_addr.ip()
            || self.listen_addr.port() == 0
            || self.api_dial_addr.port() != 8443
        {
            return Err(Failure("invalid private bridge address"));
        }
        Ok(())
    }

    #[cfg(feature = "difftest-fixture")]
    fn validate_fixture_bridge(&self) -> Result<()> {
        let addresses = [
            self.listen_addr.ip(),
            self.caddy_peer_ip,
            self.api_dial_addr.ip(),
        ];
        if !addresses
            .iter()
            .all(|ip| matches!(ip, IpAddr::V4(ip) if ip.is_loopback()))
            || addresses[0] == addresses[1]
            || addresses[0] == addresses[2]
            || addresses[1] == addresses[2]
            || self.listen_addr.port() == 0
            || self.api_dial_addr.port() == 0
            || self.object_server_addr.is_some_and(|a| {
                !matches!(a.ip(), IpAddr::V4(ip) if ip.is_loopback())
                    || a.port() != 9443
                    || addresses.contains(&a.ip())
            })
        {
            return Err(Failure("invalid loopback fixture bridge"));
        }
        Ok(())
    }
}

fn bridge_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if ip.is_private())
}

pub(crate) fn browser_host(host: &str) -> bool {
    let Some((name, port)) = host.split_once(':') else {
        return dns_host(host);
    };
    dns_host(name)
        && port
            .parse::<u16>()
            .is_ok_and(|value| value != 0 && value != 443 && value.to_string() == port)
}

fn dns_host(host: &str) -> bool {
    Url::parse(&format!("https://{host}"))
        .is_ok_and(|url| url.domain().is_some() && url.as_str() == format!("https://{host}/"))
}

fn login_valid(login: &str) -> bool {
    (1..=128).contains(&login.len())
        && login
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b',')
}
