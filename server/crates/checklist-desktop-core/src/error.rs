//! Error types for the shared cross-platform desktop core boundary.

use std::fmt;

/// Result alias for desktop-core operations.
pub type DesktopResult<T> = Result<T, DesktopError>;

/// Sanitized error boundary across desktop configuration, key storage, transport, scope, and bridge dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopError {
    InvalidConfig(&'static str),
    InvalidOrigin(&'static str),
    InvalidProtocol(&'static str),
    ScopeDenied(&'static str),
    KeyStore(&'static str),
    Transport(checklist_client_transport::Error),
    HostHook(&'static str),
    UnsupportedOperation(&'static str),
}

impl DesktopError {
    /// Stable wire error code suitable for protocol v1 bridge replies without leaking internals.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "INVALID_CONFIG",
            Self::InvalidOrigin(_) => "INVALID_ORIGIN",
            Self::InvalidProtocol(_) => "INVALID_PROTOCOL",
            Self::ScopeDenied(_) => "SCOPE_DENIED",
            Self::KeyStore(_) => "KEY_STORE_ERROR",
            Self::Transport(_) => "TRANSPORT_ERROR",
            Self::HostHook(_) => "HOST_HOOK_ERROR",
            Self::UnsupportedOperation(_) => "UNSUPPORTED_OPERATION",
        }
    }
}

impl fmt::Display for DesktopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg)
            | Self::InvalidOrigin(msg)
            | Self::InvalidProtocol(msg)
            | Self::ScopeDenied(msg)
            | Self::KeyStore(msg)
            | Self::HostHook(msg)
            | Self::UnsupportedOperation(msg) => f.write_str(msg),
            Self::Transport(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for DesktopError {}

impl From<checklist_client_transport::Error> for DesktopError {
    fn from(error: checklist_client_transport::Error) -> Self {
        Self::Transport(error)
    }
}
