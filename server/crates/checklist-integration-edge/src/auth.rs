//! Private server<->edge bridge authentication using HMAC-SHA256 and constant-time comparison.

use std::fmt;
use std::path::Path;
use std::sync::atomic::{Ordering, compiler_fence};

use ring::{digest, hmac};
use time::OffsetDateTime;

use crate::config::{MAX_SECRET_FILE_BYTES, read_private_file};
use crate::error::{EdgeError, KeyFileError};

/// Request timestamp header (Unix seconds, decimal ASCII).
pub const EDGE_TIMESTAMP_HEADER: &str = "x-checklist-edge-timestamp";
/// Request HMAC signature header (`v1=<64-hex-chars>`).
pub const EDGE_SIGNATURE_HEADER: &str = "x-checklist-edge-signature";

const MIN_BRIDGE_SECRET_BYTES: usize = 32;
const MAX_CLOCK_SKEW_SECONDS: u64 = 300;
const SIG_PREFIX: &str = "v1=";

/// Shared HMAC secret authenticating the private server<->edge bridge (zeroized on drop).
#[derive(Clone)]
pub struct BridgeSecret {
    bytes: Vec<u8>,
}

/// Incoming HTTP request parts checked during bridge HMAC verification.
#[derive(Clone, Copy, Debug)]
pub struct SignedRequestParts<'a> {
    pub method: &'a str,
    pub raw_path: &'a str,
    pub timestamp_header: Option<&'a str>,
    pub signature_header: Option<&'a str>,
    pub body: &'a [u8],
}

impl BridgeSecret {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, KeyFileError> {
        if bytes.len() < MIN_BRIDGE_SECRET_BYTES {
            return Err(KeyFileError::InvalidFormat);
        }
        Ok(Self { bytes })
    }

    pub fn load_file(path: &Path) -> Result<Self, KeyFileError> {
        let mut raw = read_private_file(path, MAX_SECRET_FILE_BYTES)?;
        while matches!(raw.last(), Some(b'\n' | b'\r')) {
            raw.pop();
        }
        Self::from_bytes(raw)
    }

    pub fn sign_request(
        &self,
        method: &str,
        raw_path: &str,
        timestamp: i64,
        body: &[u8],
    ) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.bytes);
        let tag = hmac::sign(&key, &signing_input(method, raw_path, timestamp, body));
        let mut encoded = String::with_capacity(SIG_PREFIX.len() + 64);
        encoded.push_str(SIG_PREFIX);
        for byte in tag.as_ref() {
            use std::fmt::Write;
            let _ = write!(encoded, "{byte:02x}");
        }
        encoded
    }

    pub fn verify_request(
        &self,
        parts: &SignedRequestParts<'_>,
        now: OffsetDateTime,
    ) -> Result<(), EdgeError> {
        let (Some(ts_raw), Some(sig_raw)) = (parts.timestamp_header, parts.signature_header) else {
            return Err(EdgeError::AuthMissing);
        };
        let timestamp: i64 = ts_raw.parse().map_err(|_| EdgeError::AuthInvalid)?;
        if parts.raw_path.contains('?')
            || timestamp.to_string() != ts_raw
            || now.unix_timestamp().abs_diff(timestamp) > MAX_CLOCK_SKEW_SECONDS
        {
            return Err(EdgeError::AuthInvalid);
        }
        let presented = decode_hex_signature(sig_raw).ok_or(EdgeError::AuthInvalid)?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.bytes);
        let msg = signing_input(parts.method, parts.raw_path, timestamp, parts.body);
        hmac::verify(&key, &msg, &presented).map_err(|_| EdgeError::AuthInvalid)
    }
}

fn signing_input(method: &str, raw_path: &str, timestamp: i64, body: &[u8]) -> Vec<u8> {
    let body_digest = digest::digest(&digest::SHA256, body);
    let ts = timestamp.to_string();
    let mut out = Vec::with_capacity(64 + method.len() + raw_path.len() + ts.len() + 32);
    out.extend_from_slice(b"checklist-integration-edge-bridge-v1\n");
    out.extend_from_slice(method.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(raw_path.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(ts.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(body_digest.as_ref());
    out
}

impl Drop for BridgeSecret {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
    }
}

impl fmt::Debug for BridgeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BridgeSecret([REDACTED])")
    }
}

/// Securely zeroize a byte slice in memory using volatile writes and a compiler fence.
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

fn decode_hex_signature(raw: &str) -> Option<[u8; 32]> {
    let hex = raw.strip_prefix(SIG_PREFIX)?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (dst, pair) in out.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let slice = std::str::from_utf8(pair).ok()?;
        *dst = u8::from_str_radix(slice, 16).ok()?;
    }
    Some(out)
}
