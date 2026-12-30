//! Exact keys and explicit Garage clients. The readiness client stays in `s3`.

mod keys;
mod maintenance;
pub mod metrics;
mod signing;

use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, retry::RetryConfig, timeout::TimeoutConfig,
    },
};
use aws_smithy_http_client::tls::{Provider, TlsContext, TrustStore, rustls_provider::CryptoMode};
use reqwest::Url;
use std::fmt;
use std::time::Duration;

pub use keys::{BucketNames, Locator, ReadRange, Transfer};
pub use maintenance::{Maintenance, MaintenanceEndpoint, ObjectProof};
pub use signing::{
    AgentScope, BrowserParent, BrowserScope, CHECKSUM_HEADER, GRANT_HEADER, GrantBinding,
    SignedTransfer, Signer, checksum,
};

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
    let bad = !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.origin().ascii_serialization() != value.trim_end_matches('/');
    (!bad).then_some(url).ok_or(Error::InvalidConfiguration)
}

/// Connect a raw Garage client to a qualified maintenance endpoint.
pub fn maintenance_client(
    ep: &str,
    region: &str,
    key: &str,
    secret: &str,
    ca: Option<&[u8]>,
) -> Result<Client, Error> {
    client(&maintenance_origin(ep)?, region, key, secret, ca)
}

pub(crate) fn maintenance_origin(endpoint: &str) -> Result<Url, Error> {
    let ep = origin(endpoint)?;
    let loopback = |h: &str| {
        h.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    };
    if ep.scheme() == "http" && !ep.host_str().is_some_and(loopback) {
        return Err(Error::InvalidConfiguration);
    }
    Ok(ep)
}

fn timeout_config(read_secs: u64, op_secs: u64) -> TimeoutConfig {
    TimeoutConfig::builder()
        .connect_timeout(Duration::from_secs(3))
        .read_timeout(Duration::from_secs(read_secs))
        .operation_timeout(Duration::from_secs(op_secs))
        .build()
}

pub(crate) fn default_timeout_config() -> TimeoutConfig {
    timeout_config(30, 300)
}

pub(crate) fn copy_timeout_config() -> TimeoutConfig {
    timeout_config(300, 300)
}

pub(crate) async fn head_verified_etag(
    client: &Client,
    loc: &Locator,
    bytes: u64,
    sha256: &[u8; 32],
) -> Result<String, Error> {
    let started = std::time::Instant::now();
    let req = client.head_object().bucket(loc.bucket()).key(loc.key());
    let resp = req
        .checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled)
        .send()
        .await;
    metrics::record_s3_op(metrics::S3Op::Head, resp.is_ok(), started.elapsed());
    let resp = resp.map_err(
        |e| match e.as_service_error().is_some_and(|s| s.is_not_found()) {
            true => Error::Missing,
            false => Error::Store,
        },
    )?;
    let ok = resp.content_length().and_then(|n| u64::try_from(n).ok()) == Some(bytes)
        && resp
            .checksum_sha256()
            .is_none_or(|got| got == checksum(sha256));
    ok.then_some(resp.e_tag())
        .flatten()
        .map(str::to_owned)
        .ok_or(Error::Unverified)
}

pub(crate) async fn object_absent(client: &Client, loc: &Locator) -> Result<bool, Error> {
    let started = std::time::Instant::now();
    let req = client.head_object().bucket(loc.bucket()).key(loc.key());
    let res = req.send().await;
    let not_found = res
        .as_ref()
        .err()
        .is_some_and(|e| e.as_service_error().is_some_and(|s| s.is_not_found()));
    metrics::record_s3_op(
        metrics::S3Op::Head,
        res.is_ok() || not_found,
        started.elapsed(),
    );
    match res {
        Ok(_) => Ok(false),
        Err(_) if not_found => Ok(true),
        Err(_) => Err(Error::Store),
    }
}

pub(crate) async fn copy_object_conditional(
    client: &Client,
    src: &Locator,
    dst: &Locator,
    etag: String,
) -> Result<(), Error> {
    let started = std::time::Instant::now();
    let cfg = aws_sdk_s3::Config::builder().timeout_config(copy_timeout_config());
    let res = client
        .copy_object()
        .copy_source(src.encoded_copy_source())
        .copy_source_if_match(etag)
        .bucket(dst.bucket())
        .key(dst.key())
        .customize()
        .config_override(cfg)
        .send()
        .await;
    metrics::record_s3_op(metrics::S3Op::Copy, res.is_ok(), started.elapsed());
    res.map_err(|_| Error::Store)?;
    Ok(())
}

pub(super) fn client(
    ep: &Url,
    region: &str,
    key: &str,
    secret: &str,
    ca: Option<&[u8]>,
) -> Result<Client, Error> {
    client_with_timeouts(ep, region, key, secret, ca, default_timeout_config())
}

pub(crate) fn client_with_timeouts(
    ep: &Url,
    region: &str,
    key: &str,
    secret: &str,
    ca: Option<&[u8]>,
    timeouts: TimeoutConfig,
) -> Result<Client, Error> {
    if [region, key, secret]
        .into_iter()
        .any(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_graphic()))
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
    let http = aws_smithy_http_client::Builder::new()
        .tls_provider(Provider::Rustls(CryptoMode::Ring))
        .tls_context(tls)
        .build_https();
    let cfg = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(ep.as_str())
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
        .timeout_config(timeouts)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Ok(Client::from_conf(cfg))
}

#[cfg(test)]
mod tests;
