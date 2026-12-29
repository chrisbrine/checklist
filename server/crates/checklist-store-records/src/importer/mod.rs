//! Private recovery and portable-projection operator for PostgreSQL stores.

mod files;
mod operator;
mod proof;
mod restore;

pub use operator::run_private_operator;
pub use proof::Signed;
pub use restore::{RestoreVerification, fence_restored_application};

use ring::digest::{Context, SHA256};
use serde::{Serialize, de::DeserializeOwned};
use std::{fmt, io};
use uuid::Uuid;

pub type Digest = [u8; 32];
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(&'static str),
    Conflict(&'static str),
    Unproved(&'static str),
    Fenced,
    Io(io::ErrorKind),
    Database(Option<String>),
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(out, "invalid operator input ({reason})"),
            Self::Conflict(reason) => write!(out, "operator conflict ({reason})"),
            Self::Unproved(reason) => write!(out, "operator proof required ({reason})"),
            Self::Fenced => out.write_str("destination admission is fenced"),
            Self::Io(kind) => write!(out, "unable to read the private operator file ({kind})"),
            Self::Database(code) => write!(
                out,
                "destination transaction failed ({})",
                code.as_deref().unwrap_or("driver")
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        let state = error
            .as_database_error()
            .and_then(|e| e.code())
            .map(|c| c.into_owned());
        if state.as_deref() == Some("23505") {
            return Self::Conflict("duplicate destination receipt");
        }
        Self::Database(state)
    }
}

impl From<checklist_store_core::Error> for Error {
    fn from(error: checklist_store_core::Error) -> Self {
        match error {
            checklist_store_core::Error::Fenced
            | checklist_store_core::Error::ContinuityUnproved => Self::Fenced,
            other => Self::Database(other.sqlstate().map(str::to_owned)),
        }
    }
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::Invalid("malformed JSON"))
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_jcs::to_vec(value).map_err(|_| Error::Invalid("noncanonical JSON value"))
}

pub fn digest(bytes: &[u8]) -> Digest {
    ring::digest::digest(&SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256 length")
}

fn finish(hash: Context) -> Digest {
    hash.finish().as_ref().try_into().expect("SHA-256 length")
}

fn digest_text(input: &str) -> Result<Digest> {
    if input.len() != 64 {
        return Err(Error::Invalid("SHA-256 hex digest"));
    }
    let mut output = [0u8; 32];
    for (slot, pair) in output.iter_mut().zip(input.as_bytes().chunks_exact(2)) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(output)
}

fn hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(Error::Invalid("SHA-256 hex digest")),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(value, "{byte:02x}").expect("write to string");
    }
    value
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    server: Uuid,
    incarnation: Uuid,
    build: Digest,
}
