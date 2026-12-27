//! Transport and TLS configuration for `GiteaIssueSource` (§1.3, §8.2).

use std::time::Duration;

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// Runtime transport settings for `GiteaIssueSource`.
///
/// In production, `base_url_override` is `None` so every request goes to `https://{host}/api/v1`
/// for the connection's allowlisted Gitea host, optionally trusting `fleet_ca_pem` for Fleet's
/// private Gitea instance. In tests, `base_url_override` redirects requests to an in-process
/// fake Gitea HTTP server after host allowlist verification succeeds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GiteaClientConfig {
    /// Optional local origin override (e.g. `http://127.0.0.1:43210`) for fixture tests.
    pub base_url_override: Option<String>,
    /// Optional Fleet private CA PEM bundle trusted for the configured Gitea host.
    pub fleet_ca_pem: Option<Vec<u8>>,
    /// TCP/TLS connect timeout (default 10 s, §8.2).
    pub connect_timeout: Duration,
    /// Per-request read timeout (default 30 s, §8.2).
    pub request_timeout: Duration,
}

impl Default for GiteaClientConfig {
    fn default() -> Self {
        Self {
            base_url_override: None,
            fleet_ca_pem: None,
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
        }
    }
}
