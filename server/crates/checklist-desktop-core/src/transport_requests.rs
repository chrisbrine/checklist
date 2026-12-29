//! Request validation, flat native command body building, signature envelope binding,
//! and origin-pinning helpers for `DesktopTransport`.

use crate::api_path::validate_byte_range;
use crate::config::AppConfig;
use crate::error::{DesktopError, DesktopResult};
use crate::key_store::{OwnerKeyStore, validate_owner_token};
use checklist_client_transport::command::MAX_COMMAND_ADMISSION_BYTES;
use checklist_client_transport::object::signed_url;
use checklist_domain::identity::{Digest, Envelope, encode_secret, identifier_valid};
use checklist_wire::browser_write::command_body_limit;
use reqwest::header::{self, HeaderValue};
use reqwest::{Request, RequestBuilder, Url};
use serde_json::Value;
use uuid::Uuid;

pub(crate) struct SignatureBinding<'a> {
    pub(crate) method: &'a str,
    pub(crate) command_id: Uuid,
    pub(crate) project_id: Option<&'a str>,
    pub(crate) args: &'a Value,
}

/// Build the flat top-level JSON body required by native Checklist `POST /v1/commands/{method}`
/// and owner HTTP write routes (`checklist-api-registry-core/src/input.rs`).
pub(crate) fn build_flat_command_body(
    method: &str,
    project_id: Option<&str>,
    args: &Value,
) -> DesktopResult<Value> {
    let Some(source) = args.as_object() else {
        return Err(DesktopError::InvalidProtocol(
            "command args must be a JSON object",
        ));
    };
    if source.contains_key("project_id")
        || source.contains_key("command_id")
        || source.contains_key("if_match")
    {
        return Err(DesktopError::InvalidProtocol(
            "command args must not contain reserved envelope keys",
        ));
    }
    let mut map = source.clone();
    if let Some(project_id) = project_id {
        if !identifier_valid(project_id) {
            return Err(DesktopError::ScopeDenied("invalid command project_id"));
        }
        map.insert("project_id".to_owned(), Value::String(project_id.to_owned()));
    }
    let body = Value::Object(map);
    let encoded = serde_json::to_vec(&body)
        .map_err(|_| DesktopError::InvalidProtocol("command body cannot be serialized"))?;
    if encoded.len() > command_body_limit(method) {
        return Err(DesktopError::InvalidProtocol(
            "command body exceeds size limit",
        ));
    }
    Ok(body)
}

/// Attach exact Checklist owner-proof headers (`checklist-device-id`, `checklist-challenge-id`,
/// `checklist-signature`) after verifying target binding and `Digest::command_payload`.
pub(crate) fn attach_owner_signature(
    builder: RequestBuilder,
    pinned_origin: &str,
    key_store: &dyn OwnerKeyStore,
    binding: &SignatureBinding<'_>,
    envelope: Option<&Envelope>,
) -> DesktopResult<RequestBuilder> {
    let Some(envelope) = envelope else {
        return Ok(builder);
    };
    verify_envelope_binding(envelope, pinned_origin, binding)?;
    let device_header = HeaderValue::from_str(&envelope.issuer_id)
        .map_err(|_| DesktopError::InvalidProtocol("invalid owner device header"))?;
    let signature = key_store.sign_envelope(envelope)?;
    let encoded = encode_secret(signature.as_bytes());
    let mut sig_header = HeaderValue::from_str(&encoded)
        .map_err(|_| DesktopError::KeyStore("invalid signature header"))?;
    sig_header.set_sensitive(true);
    Ok(builder
        .header("checklist-device-id", device_header)
        .header("checklist-challenge-id", envelope.challenge_id.to_string())
        .header("checklist-signature", sig_header))
}

fn verify_envelope_binding(
    envelope: &Envelope,
    pinned_origin: &str,
    binding: &SignatureBinding<'_>,
) -> DesktopResult<()> {
    if envelope.v != 1
        || envelope.purpose != "owner_command"
        || envelope.challenge_id.is_nil()
        || !identifier_valid(&envelope.issuer_id)
    {
        return Err(DesktopError::InvalidProtocol(
            "invalid owner signing envelope metadata",
        ));
    }
    if envelope.origin != pinned_origin
        || envelope.method != binding.method
        || envelope.command_id != binding.command_id
        || envelope.project_id.as_deref() != binding.project_id
    {
        return Err(DesktopError::InvalidProtocol(
            "signing envelope does not match command target",
        ));
    }
    let expected_digest =
        Digest::command_payload(binding.method, binding.project_id, binding.args)
            .map_err(|_| DesktopError::InvalidProtocol("failed to hash command payload"))?;
    if envelope.payload_sha256 != expected_digest {
        return Err(DesktopError::InvalidProtocol(
            "signing envelope payload_sha256 mismatch",
        ));
    }
    Ok(())
}

/// Attach a validated `checklist-command-admission` header when provided.
pub(crate) fn attach_admission(
    builder: RequestBuilder,
    proof: Option<&str>,
) -> DesktopResult<RequestBuilder> {
    let Some(proof) = proof else {
        return Ok(builder);
    };
    if proof.is_empty()
        || proof.len() > MAX_COMMAND_ADMISSION_BYTES
        || !proof.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(DesktopError::InvalidProtocol(
            "invalid command admission proof",
        ));
    }
    let mut header = HeaderValue::from_str(proof)
        .map_err(|_| DesktopError::InvalidProtocol("invalid command admission proof"))?;
    header.set_sensitive(true);
    Ok(builder.header("checklist-command-admission", header))
}

/// Attach a validated single HTTP byte-range header when provided.
pub(crate) fn attach_range(
    builder: RequestBuilder,
    range: Option<&str>,
) -> DesktopResult<RequestBuilder> {
    let Some(spec) = range.filter(|value| !value.is_empty()) else {
        return Ok(builder);
    };
    validate_byte_range(spec)?;
    let value = HeaderValue::from_str(spec)
        .map_err(|_| DesktopError::InvalidProtocol("invalid byte range header"))?;
    Ok(builder.header(header::RANGE, value))
}

pub(crate) fn build_checked(builder: RequestBuilder, pinned: &Url) -> DesktopResult<Request> {
    let request = builder
        .build()
        .map_err(|_| DesktopError::InvalidProtocol("failed to build HTTP request"))?;
    if request.url().origin() != pinned.origin() {
        return Err(DesktopError::InvalidOrigin(
            "request escaped pinned server origin",
        ));
    }
    Ok(request)
}

/// Validate a server-signed HTTPS transfer URL against both `signed_url` syntax rules and
/// `AppConfig`'s pinned server origin / explicit `transfer_origins` allowlist.
pub(crate) fn parse_signed_transfer_url(raw: &str, config: &AppConfig) -> DesktopResult<Url> {
    let url = signed_url(&Value::String(raw.to_owned()), |_| false)
        .ok_or(DesktopError::InvalidOrigin("invalid signed HTTPS transfer URL"))?;
    if !config.allows_transfer_origin(&url) {
        return Err(DesktopError::InvalidOrigin(
            "transfer URL origin is not in pinned allowlist",
        ));
    }
    Ok(url)
}

pub(crate) fn parse_owner_bearer(token: &str) -> DesktopResult<HeaderValue> {
    validate_owner_token("access", token)?;
    let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| DesktopError::KeyStore("invalid owner access token format"))?;
    header.set_sensitive(true);
    Ok(header)
}
