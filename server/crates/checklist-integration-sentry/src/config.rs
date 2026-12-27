//! Runtime configuration for `SentryIssueSource` (timeouts and optional test origin overrides).

use std::collections::BTreeMap;
use std::time::Duration;

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// Configuration for `SentryIssueSource` (§8.2 bounded timeouts + optional mock base URLs).
///
/// In production, `api_base_url` is `None` and `regional_base_urls` is empty, so all requests
/// go directly over HTTPS to validated `sentry.io` and regional `*.sentry.io` hosts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SentryConfig {
    /// Optional base URL override for the control plane (e.g. local mock server in tests).
    pub api_base_url: Option<String>,
    /// Optional per-regional-host base URL overrides (e.g. `"us.sentry.io"` -> mock URL).
    pub regional_base_urls: BTreeMap<String, String>,
    /// Optional public CA PEM bundle trusted for `sentry.io` and regional `*.sentry.io` hosts.
    pub public_ca_pem: Option<Vec<u8>>,
    /// TCP/TLS connect timeout (default 10 s, §8.2).
    pub connect_timeout: Duration,
    /// Per-request read timeout (default 30 s, §8.2).
    pub request_timeout: Duration,
}

impl Default for SentryConfig {
    fn default() -> Self {
        Self {
            api_base_url: None,
            regional_base_urls: BTreeMap::new(),
            public_ca_pem: None,
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
        }
    }
}

impl SentryConfig {
    /// Construct production config optionally trusting an explicit public CA PEM bundle.
    pub fn with_public_ca(public_ca_pem: Option<&[u8]>) -> Self {
        Self {
            public_ca_pem: public_ca_pem.map(<[u8]>::to_vec),
            ..Self::default()
        }
    }
}
