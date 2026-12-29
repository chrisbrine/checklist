//! Path selector decoding and `upload_reissue` body normalization for `owner_native` (CL-1034).

use axum::http::{HeaderValue, header, request::Parts};
use checklist_domain::{browser_selector, browser_write::WriteInput, json_input};
use checklist_store_core::Error;

/// Rewrite `p1_<hex>` project selectors on `/v1/projects/{selector}...` and
/// `/v1/auth/project-grants/{selector}/{issuer}/revoke` into percent-encoded native paths.
pub(crate) fn rewrite_project_selector(parts: &mut Parts) -> Result<(), Error> {
    let path = parts.uri.path();
    let (prefix, rest) = if let Some(rest) = path.strip_prefix("/v1/projects/") {
        ("/v1/projects/", rest)
    } else if let Some(rest) = path.strip_prefix("/v1/auth/project-grants/") {
        ("/v1/auth/project-grants/", rest)
    } else {
        return Ok(());
    };
    let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if !seg.starts_with("p1_") {
        return Ok(());
    }
    let decoded = browser_selector::decode(seg).ok_or(Error::InvalidInput)?;
    let encoded = percent_encode_segment(&decoded);
    let mut next = if tail.is_empty() {
        format!("{prefix}{encoded}")
    } else {
        format!("{prefix}{encoded}/{tail}")
    };
    if let Some(query) = parts.uri.query() {
        next.push('?');
        next.push_str(query);
    }
    parts.uri = next.parse().map_err(|_| Error::InvalidInput)?;
    Ok(())
}

fn percent_encode_segment(decoded: &str) -> String {
    let mut encoded = String::with_capacity(decoded.len());
    for byte in decoded.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Normalize `POST /v1/projects/{p}/uploads/{u}/reissue` payloads: accept either
/// the browser `WriteInput` wrapper (`{project_id?, args: {...}}`) or raw native selector JSON.
pub(crate) fn normalize_reissue_body(parts: &mut Parts, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let payload = if let Ok(wire) = json_input::decode_unique::<WriteInput>(bytes) {
        if !wire.args.is_object() {
            return Err(Error::InvalidInput);
        }
        serde_json::to_vec(&wire.args).map_err(|_| Error::InvalidInput)?
    } else {
        bytes.to_vec()
    };
    parts.headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&payload.len().to_string()).map_err(|_| Error::InvalidInput)?,
    );
    parts
        .extensions
        .remove::<std::sync::Arc<crate::base::framing::JsonFrame>>();
    Ok(payload)
}
