//! Transport shared by broker-side signed object downloads and uploads.

use crate::{
    Error,
    command::{Admission, canonical_id, known_outcome},
    http::with_json,
    transfer_commit::in_flight,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::identity::Digest;
use reqwest::{Client, RequestBuilder, Url, header};
use serde_json::Value;
use uuid::Uuid;

pub fn signed_url(value: &Value, fixture_url: impl FnOnce(&Url) -> bool) -> Option<Url> {
    let url = Url::parse(value.as_str()?).ok()?;
    ((url.scheme() == "https" || fixture_url(&url))
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.query().is_some())
    .then_some(url)
}

pub fn upload(
    client: &Client,
    transfer: &Value,
    size: u64,
    digest: Digest,
    fixture_url: impl FnOnce(&Url) -> bool,
) -> Result<RequestBuilder, Error> {
    let refused = || Error::Protocol("invalid signed object upload");
    let url = signed_url(&transfer["url"], fixture_url).ok_or_else(refused)?;
    let headers = transfer["headers"].as_object().ok_or_else(refused)?;
    let length = size.to_string();
    let checksum = STANDARD.encode(digest.as_bytes());
    let mut grant = headers
        .get("x-checklist-grant")
        .and_then(Value::as_str)
        .filter(|grant| canonical_id(grant).is_ok())
        .and_then(|grant| header::HeaderValue::from_str(grant).ok())
        .ok_or_else(refused)?;
    if headers.len() != 3
        || headers.get("content-length").and_then(Value::as_str) != Some(&length)
        || headers.get("x-amz-checksum-sha256").and_then(Value::as_str) != Some(&checksum)
    {
        return Err(refused());
    }
    grant.set_sensitive(true);
    Ok(client
        .put(url)
        .header("x-amz-checksum-sha256", checksum)
        .header("x-checklist-grant", grant))
}

pub fn command_request(
    request: RequestBuilder,
    args: &Value,
    admission: &Admission,
) -> Result<RequestBuilder, Error> {
    let mut proof = header::HeaderValue::from_str(admission.proof())
        .map_err(|_| Error::Protocol("invalid server command admission"))?;
    proof.set_sensitive(true);
    with_json(
        request
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", proof),
        args,
    )
}

pub fn command_result(reply: Value, id: Uuid) -> Result<Value, Error> {
    if known_outcome(&reply, id).is_some()
        || in_flight(&reply, id)
        || unavailable_receipt_id(&reply) == Some(id)
        || reply.get("command_id").is_none() && reply["error"].is_object()
    {
        Ok(reply)
    } else {
        Err(Error::Protocol("invalid object command receipt"))
    }
}

/// The command ID of a bounded `RECEIPT_UNAVAILABLE` refusal. The refusal
/// has only `command_id` and `error {code, details}`; `details` explains the
/// reason (CL-622) and is empty from a server before CL-622.
pub fn unavailable_receipt_id(reply: &Value) -> Option<Uuid> {
    let id = canonical_id(reply["command_id"].as_str()?).ok()?;
    let error = reply["error"].as_object()?;
    let bounded = reply.as_object()?.len() == 2
        && error.len() == 2
        && error.get("code")? == "RECEIPT_UNAVAILABLE"
        && error.get("details")?.is_object();
    bounded.then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unavailable_receipt_is_returned_only_for_the_requested_command() {
        let id = Uuid::new_v4();
        let explained =
            json!({"reason":"receipt_read_failed","retryable":true,"next_step":"Retry."});
        for details in [json!({}), explained] {
            let reply =
                json!({"command_id":id,"error":{"code":"RECEIPT_UNAVAILABLE","details":details}});
            assert_eq!(unavailable_receipt_id(&reply), Some(id));
            assert_eq!(command_result(reply.clone(), id), Ok(reply.clone()));
            assert!(command_result(reply, Uuid::new_v4()).is_err());
        }
        let extra =
            json!({"command_id":id,"data":{},"error":{"code":"RECEIPT_UNAVAILABLE","details":{}}});
        assert_eq!(unavailable_receipt_id(&extra), None);
        let other = json!({"command_id":id,"error":{"code":"FORBIDDEN","details":{}}});
        assert_eq!(unavailable_receipt_id(&other), None);
    }
}
