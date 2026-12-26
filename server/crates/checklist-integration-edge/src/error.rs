//! Sanitized error types for `checklist-integration-edge` (§8.4).

use std::fmt;

use checklist_integration_core::{IntegrationReasonCode, IntegrationRefusalCode, SourceError};
use time::OffsetDateTime;

/// Errors returned while loading or validating secret/key files at startup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyFileError {
    Missing,
    NotRegularFile,
    PermissionsTooBroad,
    TooLarge,
    InvalidFormat,
    DuplicateVersion(u8),
    EmptyKeyRing,
    Io,
}

impl fmt::Display for KeyFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "key file is missing",
            Self::NotRegularFile => "key path must be a regular file",
            Self::PermissionsTooBroad => "key file permissions must be mode 0600 or stricter",
            Self::TooLarge => "key file exceeds size limit",
            Self::InvalidFormat => "key file has invalid key material",
            Self::DuplicateVersion(_) => "key file contains duplicate key version",
            Self::EmptyKeyRing => "key file contains no keys",
            Self::Io => "failed to read key file",
        })
    }
}

impl std::error::Error for KeyFileError {}

/// Errors produced by the egress HTTP client and SSRF/redirect/size guards (§8.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EgressError {
    NonHttpsScheme,
    InvalidUrl,
    HostDisallowed,
    SsrfBlocked,
    DnsFailed,
    TooManyRedirects,
    InvalidRedirect,
    ResponseTooLarge {
        max_bytes: u64,
    },
    TlsConfigInvalid,
    TransportFailed,
    Timeout,
    RateLimited {
        retry_after_at: Option<OffsetDateTime>,
    },
}

impl EgressError {
    /// Fixed §8.4 log reason code label for egress refusals and failures.
    pub const fn log_reason(&self) -> &'static str {
        match self {
            Self::NonHttpsScheme => "non_https_scheme",
            Self::InvalidUrl => "invalid_url",
            Self::HostDisallowed => "host_disallowed",
            Self::SsrfBlocked => "ssrf_blocked",
            Self::DnsFailed => "dns_failed",
            Self::TooManyRedirects => "too_many_redirects",
            Self::InvalidRedirect => "invalid_redirect",
            Self::ResponseTooLarge { .. } => "response_too_large",
            Self::TlsConfigInvalid => "tls_config_invalid",
            Self::TransportFailed => "transport_failed",
            Self::Timeout => "timeout",
            Self::RateLimited { .. } => "rate_limited",
        }
    }

    pub fn into_attachment_source_error(self, filename: &str, host: &str) -> SourceError {
        let filename = filename.to_owned();
        match self {
            Self::NonHttpsScheme | Self::InvalidUrl | Self::HostDisallowed | Self::SsrfBlocked => {
                SourceError::AttachmentHostDisallowed {
                    filename,
                    host: host.to_owned(),
                }
            }
            Self::ResponseTooLarge { max_bytes } => SourceError::AttachmentTooLarge {
                filename,
                max_bytes,
                observed_bytes: None,
            },
            Self::RateLimited { retry_after_at } => SourceError::RateLimited {
                retry_after_at,
                message: "external provider rate limited request".to_owned(),
            },
            _ => SourceError::ProviderUnreachable {
                status: None,
                message: self.to_string(),
            },
        }
    }
}

impl fmt::Display for EgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NonHttpsScheme => "outbound URL must use https",
            Self::InvalidUrl => "invalid outbound URL",
            Self::HostDisallowed => "target host is not allowlisted for provider",
            Self::SsrfBlocked => "target resolved to a disallowed network address",
            Self::DnsFailed => "DNS resolution failed",
            Self::TooManyRedirects => "redirect hop limit exceeded",
            Self::InvalidRedirect => "redirect location is invalid",
            Self::ResponseTooLarge { .. } => "upstream response exceeded byte limit",
            Self::TlsConfigInvalid => "egress TLS configuration is invalid",
            Self::TransportFailed => "outbound HTTPS transport failed",
            Self::Timeout => "outbound HTTPS request timed out",
            Self::RateLimited { .. } => "outbound request rate limited",
        })
    }
}

impl std::error::Error for EgressError {}

/// Internal edge service errors mapped cleanly to sanitized HTTP responses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EdgeError {
    AuthMissing,
    AuthInvalid,
    BadRequest(&'static str),
    CredentialHandleInvalid,
    CredentialDecryptFailed,
    CredentialEncryptFailed,
    HandleCapacityExceeded,
    Refusal(IntegrationRefusalCode),
    Source(SourceError),
    AttachmentUploadFailed(&'static str),
    AppFlowUnsupported,
    AppFlowFailed(&'static str),
    Internal(&'static str),
}

impl EdgeError {
    pub const fn reason_code(&self) -> Option<IntegrationReasonCode> {
        match self {
            Self::Source(err) => err.reason_code(),
            Self::CredentialDecryptFailed => Some(IntegrationReasonCode::CredentialRejected),
            _ => None,
        }
    }

    pub fn missing_permissions(&self) -> Vec<String> {
        match self {
            Self::Source(err) => err.missing_permissions().to_vec(),
            _ => Vec::new(),
        }
    }

    pub const fn retry_after_at(&self) -> Option<OffsetDateTime> {
        match self {
            Self::Source(err) => err.retry_after(),
            _ => None,
        }
    }

    pub fn safe_message(&self) -> &'static str {
        crate::error_mapping::edge_meta(self).message
    }
}

impl From<IntegrationRefusalCode> for EdgeError {
    fn from(code: IntegrationRefusalCode) -> Self {
        Self::Refusal(code)
    }
}

impl From<SourceError> for EdgeError {
    fn from(err: SourceError) -> Self {
        Self::Source(err)
    }
}

/// Errors returned by `IntegrationEdgeClient` when calling the private edge bridge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EdgeClientError {
    InvalidConfig(&'static str),
    TransportUnavailable,
    ResponseTooLarge,
    InvalidResponse,
    EdgeRefused {
        status: u16,
        code: String,
        reason_code: Option<IntegrationReasonCode>,
        missing_permissions: Vec<String>,
        retry_after_at: Option<OffsetDateTime>,
        message: String,
    },
}

impl fmt::Display for EdgeClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => f.write_str(msg),
            Self::TransportUnavailable => f.write_str("integration edge transport unavailable"),
            Self::ResponseTooLarge => f.write_str("integration edge response exceeded limit"),
            Self::InvalidResponse => f.write_str("integration edge returned invalid response"),
            Self::EdgeRefused {
                status,
                code,
                message,
                ..
            } => write!(f, "integration edge refused ({status} {code}): {message}"),
        }
    }
}

impl std::error::Error for EdgeClientError {}
