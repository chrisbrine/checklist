//! Canonical API path/query parser, strict RFC 4648 base64 decoder, and transfer header
//! validators shared by `DesktopScope`, `DesktopTransport`, and `DesktopBridge`.
//!
//! Parsing `/v1/...` paths and query parameters in one place eliminates parser desync between
//! scope enforcement and upstream HTTP request construction.

use crate::error::{DesktopError, DesktopResult};
use checklist_wire::browser_write::decode_form_component;

const MAX_PATH_BYTES: usize = 16_384;
const MAX_UPLOAD_TOKEN_BYTES: usize = 512;
const MAX_RANGE_HEADER_BYTES: usize = 64;

/// Strictly parsed and percent-decoded relative `/v1/...` path segments and query pairs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedApiPath {
    pub(crate) segments: Vec<String>,
    pub(crate) query: Vec<(String, String)>,
}

/// Parse and percent-decode a relative `/v1/...` API path and query string once.
///
/// Rejects fragments (`#`), backslashes (`\`), scheme prefixes (`://`), ASCII control characters,
/// whitespace, empty or dot path segments (including percent-encoded `.` / `..`), and malformed
/// percent escapes.
pub(crate) fn parse_api_path(raw: &str) -> DesktopResult<ParsedApiPath> {
    if raw.len() > MAX_PATH_BYTES || !raw.starts_with("/v1/") {
        return Err(DesktopError::ScopeDenied("API path must start with /v1/"));
    }
    if raw.contains('#')
        || raw.contains('\\')
        || raw.contains("://")
        || raw.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(DesktopError::ScopeDenied(
            "API path contains forbidden characters",
        ));
    }
    let (raw_path, raw_query) = raw.split_once('?').unwrap_or((raw, ""));
    let segments = decode_path_segments(raw_path)?;
    let query = decode_query_pairs(raw_query)?;
    Ok(ParsedApiPath { segments, query })
}

fn decode_path_segments(raw_path: &str) -> DesktopResult<Vec<String>> {
    let mut segments = Vec::new();
    for raw_part in raw_path.trim_start_matches('/').split('/') {
        let decoded = decode_percent_segment(raw_part)
            .ok_or(DesktopError::ScopeDenied("malformed API path segment"))?;
        if decoded.is_empty()
            || decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
        {
            return Err(DesktopError::ScopeDenied("malformed API path segment"));
        }
        segments.push(decoded);
    }
    Ok(segments)
}

fn decode_percent_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = if bytes[index] == b'%' {
            let hi = hex_nibble(*bytes.get(index + 1)?)?;
            let lo = hex_nibble(*bytes.get(index + 2)?)?;
            index += 2;
            (hi << 4) | lo
        } else {
            bytes[index]
        };
        out.push(byte);
        index += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.chars().any(char::is_control)).then_some(decoded)
}

fn decode_query_pairs(raw_query: &str) -> DesktopResult<Vec<(String, String)>> {
    if raw_query.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for part in raw_query.split('&') {
        if part.is_empty() {
            return Err(DesktopError::ScopeDenied("malformed query parameter"));
        }
        let (raw_key, raw_value) = part.split_once('=').unwrap_or((part, ""));
        let key = decode_form_component(raw_key)
            .ok_or(DesktopError::ScopeDenied("malformed percent-encoded query key"))?;
        let value = decode_form_component(raw_value).ok_or(DesktopError::ScopeDenied(
            "malformed percent-encoded query value",
        ))?;
        pairs.push((key, value));
    }
    Ok(pairs)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Strictly decode standard RFC 4648 base64 bytes bounded by `max_bytes`.
pub(crate) fn decode_base64_bounded(encoded: &str, max_bytes: usize) -> DesktopResult<Vec<u8>> {
    if encoded.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = encoded.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(DesktopError::InvalidProtocol("invalid base64 payload length"));
    }
    let max_encoded = max_bytes.div_ceil(3).saturating_mul(4);
    if bytes.len() > max_encoded {
        return Err(DesktopError::InvalidProtocol("upload exceeds desktop limit"));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let last_chunk = bytes.len() / 4 - 1;
    for (index, quad) in bytes.chunks_exact(4).enumerate() {
        decode_b64_quad(quad, index == last_chunk, &mut out)?;
    }
    if out.len() > max_bytes {
        return Err(DesktopError::InvalidProtocol("upload exceeds desktop limit"));
    }
    Ok(out)
}

fn decode_b64_quad(quad: &[u8], is_last: bool, out: &mut Vec<u8>) -> DesktopResult<()> {
    let invalid = DesktopError::InvalidProtocol("invalid base64 upload payload");
    let a = b64_value(quad[0]).ok_or_else(|| invalid.clone())?;
    let b = b64_value(quad[1]).ok_or_else(|| invalid.clone())?;
    if quad[2] == b'=' {
        if !is_last || quad[3] != b'=' || (b & 0x0f) != 0 {
            return Err(invalid);
        }
        out.push((a << 2) | (b >> 4));
        return Ok(());
    }
    let c = b64_value(quad[2]).ok_or_else(|| invalid.clone())?;
    if quad[3] == b'=' {
        if !is_last || (c & 0x03) != 0 {
            return Err(invalid);
        }
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        return Ok(());
    }
    let d = b64_value(quad[3]).ok_or(invalid)?;
    out.push((a << 2) | (b >> 4));
    out.push((b << 4) | (c >> 2));
    out.push((c << 6) | d);
    Ok(())
}

fn b64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Validate a one-shot upload token passed over desktop IPC.
pub(crate) fn validate_upload_token(token: &str) -> DesktopResult<()> {
    if token.is_empty()
        || token.len() > MAX_UPLOAD_TOKEN_BYTES
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(DesktopError::InvalidProtocol("invalid upload token"));
    }
    Ok(())
}

/// Validate a single HTTP byte-range header value (`bytes=<start>-<end>` or `bytes=<start>-`).
pub(crate) fn validate_byte_range(spec: &str) -> DesktopResult<()> {
    let invalid = DesktopError::InvalidProtocol("invalid byte range header");
    if spec.len() > MAX_RANGE_HEADER_BYTES {
        return Err(invalid);
    }
    let suffix = spec.strip_prefix("bytes=").ok_or_else(|| invalid.clone())?;
    let (raw_start, raw_end) = suffix.split_once('-').ok_or_else(|| invalid.clone())?;
    let start = parse_decimal_u64(raw_start).ok_or_else(|| invalid.clone())?;
    if raw_end.is_empty() {
        return Ok(());
    }
    let end = parse_decimal_u64(raw_end).ok_or_else(|| invalid.clone())?;
    if end < start {
        return Err(invalid);
    }
    Ok(())
}

fn parse_decimal_u64(raw: &str) -> Option<u64> {
    (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse::<u64>().ok())
        .flatten()
}
