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
    pub const fn log_reason(&self) -> &'static str {
        self.reason_and_message().0
    }

    const fn reason_and_message(&self) -> (&'static str, &'static str) {
        match self {
            Self::NonHttpsScheme => ("non_https_scheme", "outbound URL must use https"),
            Self::InvalidUrl => ("invalid_url", "invalid outbound URL"),
            Self::HostDisallowed => ("host_disallowed", "target host is not allowlisted"),
            Self::SsrfBlocked => (
                "ssrf_blocked",
                "target resolved to disallowed network address",
            ),
            Self::DnsFailed => ("dns_failed", "DNS resolution failed"),
            Self::TooManyRedirects => ("too_many_redirects", "redirect hop limit exceeded"),
            Self::InvalidRedirect => ("invalid_redirect", "redirect location is invalid"),
            Self::ResponseTooLarge { .. } => ("response_too_large", "response exceeded byte limit"),
            Self::TlsConfigInvalid => ("tls_config_invalid", "egress TLS config is invalid"),
            Self::TransportFailed => ("transport_failed", "outbound HTTPS transport failed"),
            Self::Timeout => ("timeout", "outbound HTTPS request timed out"),
            Self::RateLimited { .. } => ("rate_limited", "outbound request rate limited"),
        }
    }

    pub fn into_attachment_source_error(self, filename: &str, host: &str) -> SourceError {
        let (filename, host) = (filename.to_owned(), host.to_owned());
        match self {
            Self::NonHttpsScheme | Self::InvalidUrl | Self::HostDisallowed | Self::SsrfBlocked => {
                SourceError::AttachmentHostDisallowed { filename, host }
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
        f.write_str(self.reason_and_message().1)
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
    OAuthRefreshRequired,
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
            Self::OAuthRefreshRequired => Some(IntegrationReasonCode::CredentialExpired),
            _ => None,
        }
    }

    pub fn missing_permissions(&self) -> Vec<String> {
        let Self::Source(err) = self else {
            return Vec::new();
        };
        err.missing_permissions().to_vec()
    }

    pub const fn retry_after_at(&self) -> Option<OffsetDateTime> {
        let Self::Source(err) = self else { return None };
        err.retry_after()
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
                status: s,
                code: c,
                message: m,
                ..
            } => {
                write!(f, "integration edge refused ({s} {c}): {m}")
            }
        }
    }
}
impl std::error::Error for EdgeClientError {}
