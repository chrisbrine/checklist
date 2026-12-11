//! Exact keys and explicit Garage clients. The readiness client stays in `s3`.
mod keys;
mod maintenance;
mod signing;

pub use keys::{BucketNames, Locator, ReadRange, Transfer};
pub use maintenance::{Maintenance, MaintenanceEndpoint, ObjectProof};
pub use signing::checksum;
pub use signing::{
    AgentScope, BrowserParent, BrowserScope, CHECKSUM_HEADER, GRANT_HEADER, GrantBinding,
    SignedTransfer, Signer,
};

use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, retry::RetryConfig, timeout::TimeoutConfig,
    },
};
use aws_smithy_http_client::{
    Builder,
    tls::{Provider, TlsContext, TrustStore, rustls_provider::CryptoMode},
};
use reqwest::Url;
use std::{fmt, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    InvalidKey,
    InvalidTransfer,
    Signing,
    Conflict,
    Missing,
    Unverified,
    Store,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SDK errors may contain URLs, SDK headers and raw object names.
        f.write_str(match self {
            Self::InvalidConfiguration => "invalid Garage configuration",
            Self::InvalidKey => "invalid object locator",
            Self::InvalidTransfer => "invalid exact transfer",
            Self::Signing => "transfer signing failed",
            Self::Conflict => "object destination already reserved or present",
            Self::Missing => "object missing",
            Self::Unverified => "object bytes could not be verified",
            Self::Store => "object store operation failed",
        })
    }
}

impl std::error::Error for Error {}

pub(super) fn origin(value: &str) -> Result<Url, Error> {
    let url = Url::parse(value).map_err(|_| Error::InvalidConfiguration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.origin().ascii_serialization() != value.trim_end_matches('/')
    {
        return Err(Error::InvalidConfiguration);
    }
    Ok(url)
}

/// Connect a raw Garage client to a qualified maintenance endpoint.
pub fn maintenance_client(
    endpoint: &str,
    region: &str,
    key: &str,
    secret: &str,
    ca: Option<&[u8]>,
) -> Result<Client, Error> {
    client(&maintenance_origin(endpoint)?, region, key, secret, ca)
}

pub(crate) fn maintenance_origin(endpoint: &str) -> Result<Url, Error> {
    let endpoint = origin(endpoint)?;
    if endpoint.scheme() == "http"
        && !endpoint.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        })
    {
        return Err(Error::InvalidConfiguration);
    }
    Ok(endpoint)
}

pub(super) fn client(
    endpoint: &Url,
    region: &str,
    key: &str,
    secret: &str,
    ca: Option<&[u8]>,
) -> Result<Client, Error> {
    if [region, key, secret]
        .into_iter()
        .any(|value| value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()))
    {
        return Err(Error::InvalidConfiguration);
    }
    let mut roots = TrustStore::default();
    if let Some(ca) = ca {
        roots.add_pem_certificate(ca);
    }
    let tls = TlsContext::builder()
        .with_trust_store(roots)
        .build()
        .map_err(|_| Error::InvalidConfiguration)?;
    let http = Builder::new()
        .tls_provider(Provider::Rustls(CryptoMode::Ring))
        .tls_context(tls)
        .build_https();
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(endpoint.as_str())
        .region(Region::new(region.to_owned()))
        .credentials_provider(Credentials::new(
            key,
            secret,
            None,
            None,
            "checklist-garage",
        ))
        .http_client(http)
        .force_path_style(true)
        .retry_config(RetryConfig::disabled())
        .timeout_config(
            TimeoutConfig::builder()
                .connect_timeout(Duration::from_secs(3))
                .operation_timeout(Duration::from_secs(30))
                .build(),
        )
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Ok(Client::from_conf(config))
}
