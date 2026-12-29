//! Bounded HTTP requests, response streams and endpoint health for Checklist clients.

pub mod attachment;
pub mod call_metadata;
pub mod command;
pub mod file_scopes;
pub mod frames;
pub mod health;
pub mod http;
pub mod mcp;
pub mod object;
pub mod projection;
pub mod reply_write;
pub mod source;
pub mod sse;
mod staged_file;
pub mod transfer_commit;

/// Platform-generic local duplex stream for broker attachment and inspection handoffs.
#[cfg(unix)]
pub type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
pub type LocalStream = tokio::io::DuplexStream;

pub use staged_file::StagedFile;

use checklist_domain::identity::AttestationError;
use reqwest::StatusCode;
use std::{fmt, time::Duration};
use uuid::Uuid;

pub const FRAME_BYTES: usize = 24 * 1024 * 1024;
pub const REQUEST_TIME: Duration = Duration::from_secs(55);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(&'static str),
    Network,
    Http(StatusCode),
    Protocol(&'static str),
    Unknown(Uuid),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Protocol(message) => f.write_str(message),
            Self::Network => f.write_str("Checklist HTTPS connection failed"),
            Self::Http(status) => write!(f, "Checklist returned HTTP {status}"),
            Self::Unknown(id) => write!(f, "command {id} outcome unknown"),
        }
    }
}

impl std::error::Error for Error {}

impl From<AttestationError> for Error {
    fn from(error: AttestationError) -> Self {
        match error {
            AttestationError::Invalid(message) => Self::Invalid(message),
            AttestationError::Protocol(message) => Self::Protocol(message),
        }
    }
}

impl Error {
    pub fn uncertain(&self) -> bool {
        matches!(self, Self::Network | Self::Protocol(_))
            || matches!(self, Self::Http(status) if status.is_server_error())
    }
}

/// Encode bytes as lowercase ASCII hexadecimal in one allocation.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}
