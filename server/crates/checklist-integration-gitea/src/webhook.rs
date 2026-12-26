//! Constant-time `X-Gitea-Signature` HMAC-SHA256 webhook nudge verification (§8.3).
//!
//! Verification runs strictly over raw HTTP body bytes before any JSON parsing.
//! Verified webhook payloads are never parsed, trusted, or stored; a valid signature
//! yields only a minimal `WebhookNudge` instructing Checklist to start or join a
//! per-project check for the linked project.

use checklist_integration_core::{SourceError, WebhookHeaders, WebhookNudge};
use ring::hmac;

use crate::manifest::GITEA_PROVIDER_ID;

/// HTTP header carrying the lowercase hex HMAC-SHA256 signature sent by Gitea (§8.3).
pub const GITEA_SIGNATURE_HEADER: &str = "X-Gitea-Signature";
/// Optional HTTP header naming the Gitea webhook event category (e.g. `issues`).
pub const GITEA_EVENT_HEADER: &str = "X-Gitea-Event";
/// Optional HTTP header carrying Gitea's webhook delivery identifier.
pub const GITEA_DELIVERY_HEADER: &str = "X-Gitea-Delivery";

const SHA256_BYTES: usize = 32;
const SHA256_HEX_LEN: usize = SHA256_BYTES * 2;
const MAX_EVENT_LEN: usize = 64;
const MAX_DELIVERY_LEN: usize = 128;

/// Verify a Gitea webhook nudge signature in constant time without parsing or storing `body`.
///
/// Rejects empty secrets, missing/malformed `X-Gitea-Signature` headers, and signature
/// mismatches with `SourceError::WebhookSignatureInvalid` (`INTEGRATION_WEBHOOK_SIGNATURE_INVALID`).
pub fn verify_gitea_webhook_signature(
    headers: &WebhookHeaders,
    body: &[u8],
    secret: &[u8],
) -> Result<WebhookNudge, SourceError> {
    if secret.is_empty() {
        return Err(SourceError::WebhookSignatureInvalid);
    }
    let raw_signature = headers
        .get(GITEA_SIGNATURE_HEADER)
        .ok_or(SourceError::WebhookSignatureInvalid)?;
    let signature_bytes = decode_strict_lower_hex_sha256(raw_signature)
        .ok_or(SourceError::WebhookSignatureInvalid)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    hmac::verify(&key, body, &signature_bytes).map_err(|_| SourceError::WebhookSignatureInvalid)?;
    Ok(WebhookNudge {
        provider_id: GITEA_PROVIDER_ID.to_owned(),
        external_scope: None,
        event_kind: sanitize_event_kind(headers.get(GITEA_EVENT_HEADER)),
        delivery_id: sanitize_delivery_id(headers.get(GITEA_DELIVERY_HEADER)),
    })
}

fn decode_strict_lower_hex_sha256(raw: &str) -> Option<[u8; SHA256_BYTES]> {
    let valid = raw.len() == SHA256_HEX_LEN
        && raw
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !valid {
        return None;
    }
    let mut digest = [0u8; SHA256_BYTES];
    for (slot, pair) in digest.iter_mut().zip(raw.as_bytes().chunks_exact(2)) {
        let pair_str = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(pair_str, 16).ok()?;
    }
    Some(digest)
}

fn sanitize_event_kind(raw: Option<&str>) -> String {
    let Some(value) = raw.map(str::trim) else {
        return "nudge".to_owned();
    };
    let valid = !value.is_empty()
        && value.len() <= MAX_EVENT_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        value.to_ascii_lowercase()
    } else {
        "nudge".to_owned()
    }
}

fn sanitize_delivery_id(raw: Option<&str>) -> Option<String> {
    let value = raw.map(str::trim)?;
    let valid = !value.is_empty()
        && value.len() <= MAX_DELIVERY_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'<' && b != b'>');
    valid.then(|| value.to_owned())
}
