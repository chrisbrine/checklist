//! A client bound to one server URL and one TLS trust configuration.

use reqwest::{Certificate, Client, StatusCode, Url, redirect::Policy};
use std::{net::IpAddr, time::Duration};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CA_PEM_BYTES: usize = 1024 * 1024;

pub enum Trust<'a> {
    Platform,
    PemRoots(&'a [u8]),
}

pub struct Endpoint {
    url: Url,
    client: Client,
}

impl Endpoint {
    pub fn new(base_url: &str, trust: Trust<'_>) -> Result<Self, &'static str> {
        let url = parse_url(base_url)?;
        let mut builder = Client::builder()
            .https_only(url.scheme() == "https")
            .timeout(HEALTH_TIMEOUT)
            .redirect(Policy::none())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd();

        if let Trust::PemRoots(pem) = trust {
            builder = builder.tls_certs_only(endpoint_roots(&url, pem)?);
        }

        let client = builder
            .build()
            .map_err(|_| "could not configure endpoint TLS")?;
        Ok(Self { url, client })
    }

    pub async fn check_health(&self) -> Result<(), String> {
        let response = self
            .client
            .get(health_url(self.url.clone()))
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        if response.status() == StatusCode::OK {
            Ok(())
        } else {
            Err(format!("server returned HTTP {}", response.status()))
        }
    }
}

pub async fn check_health(base_url: &str) -> Result<(), String> {
    Endpoint::new(base_url, Trust::Platform)?
        .check_health()
        .await
}

fn endpoint_roots(url: &Url, pem: &[u8]) -> Result<Vec<Certificate>, &'static str> {
    if url.scheme() != "https" || pem.len() > MAX_CA_PEM_BYTES {
        return Err("invalid endpoint CA roots");
    }
    let roots = Certificate::from_pem_bundle(pem).map_err(|_| "invalid endpoint CA roots")?;
    if roots.is_empty() {
        return Err("invalid endpoint CA roots");
    }
    Ok(roots)
}

fn parse_url(base_url: &str) -> Result<Url, &'static str> {
    let authority = base_url
        .split_once("://")
        .map(|(_, suffix)| suffix.split('/').next().unwrap_or_default())
        .ok_or("invalid server URL")?;
    if authority.is_empty()
        || authority.contains('@')
        || base_url.contains('\\')
        || base_url.bytes().any(|byte| byte.is_ascii_whitespace())
        || base_url.len() > 16 * 1024
    {
        return Err("invalid server URL");
    }

    let url = Url::parse(base_url).map_err(|_| "invalid server URL")?;
    let loopback = url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
            && authority
                .strip_prefix(host)
                .is_some_and(|port| port.is_empty() || port.starts_with(':'))
    });
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("expected an HTTPS server URL or a numeric loopback HTTP URL");
    }
    Ok(url)
}

fn health_url(mut url: Url) -> Url {
    url.path_segments_mut()
        .expect("validated HTTP origin")
        .pop_if_empty()
        .push("healthz");
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_health_path_to_base_url() {
        let url = parse_url("https://example.test/checklist/").unwrap();
        assert_eq!(
            health_url(url).as_str(),
            "https://example.test/checklist/healthz"
        );
    }

    #[test]
    fn allows_plain_http_only_for_canonical_numeric_loopback() {
        for valid in ["http://127.0.0.1:8080", "http://[::1]:8080"] {
            assert!(parse_url(valid).is_ok());
        }
        for invalid in [
            "http://localhost",
            "http://127.1",
            "http://example.test",
            "https://example.test?query=value",
            "https://example.test/#fragment",
            "https://@example.test",
            "https://example.test\\alt.test",
            "https:///example.test",
        ] {
            assert!(parse_url(invalid).is_err());
        }
    }
}
