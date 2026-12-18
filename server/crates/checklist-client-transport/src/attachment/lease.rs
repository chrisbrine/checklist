use super::{
    Broker, Download, OBJECT_LIMIT, Result, binding_error,
    bytes::Output,
    refusal::{
        Refusal, body_refusal, check_transfer_response, classify_client_error,
        classify_reqwest_error, first_difference,
    },
};
use crate::{command::canonical_id, http::send, object::signed_url};
use checklist_domain::{
    evidence_wire::{
        self, LeaseSelector, check_lease_bounds, enrich_transfer_unavailable,
        transfer_header_mismatch,
    },
    identity::Digest,
};
use reqwest::{Response, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub(super) const RANGE_BYTES: u64 = 8 * 1024 * 1024;
const LEASE_REFUSED: &str = "ATTACHMENT_LEASE_REFUSED";

#[derive(Deserialize)]
pub(super) struct Lease {
    id: String,
    project_id: String,
    representation: String,
    object_id: Uuid,
    object_version: i64,
    pub(super) size: u64,
    pub(super) offset: u64,
    pub(super) length: u64,
    pub(super) sha256: Digest,
    #[serde(default)]
    pub(super) chunk_sha256: Option<Digest>,
}

/// The service says why it signed no transfer for a stored lease.
fn unsigned_reason(data: &Value) -> Result<()> {
    match data["transfer_unavailable"]["reason"].as_str() {
        Some(reason) => Err(Refusal::malformed("transfer", "transfer", reason)),
        None => Ok(()),
    }
}

impl Lease {
    pub(super) fn parse(data: &Value, call: &Download) -> Result<Self> {
        let lease: Self = serde_json::from_value(data.clone())
            .map_err(|error| Refusal::malformed("lease_shape", "data", &error.to_string()))?;
        let whole_stream = lease.is_whole_stream(data);
        lease.check_call(call)?;
        lease.check_bounds(whole_stream)?;
        Ok(lease)
    }

    fn is_whole_stream(&self, data: &Value) -> bool {
        self.offset == 0
            && self.length == self.size
            && data["transfer"]["headers"]
                .as_object()
                .is_none_or(|fields| !fields.contains_key("range"))
    }

    fn check_call(&self, call: &Download) -> Result<()> {
        // A preview request may fall back to the original; the reverse never happens.
        let fallback = call.representation == "preview" && self.representation == "original";
        if !fallback {
            first_difference(
                "request",
                &[(
                    "representation",
                    json!(call.representation),
                    json!(self.representation),
                )],
            )?;
        }
        first_difference(
            "request",
            &[
                ("id", json!(call.attachment), json!(self.id)),
                ("project_id", json!(call.project), json!(self.project_id)),
            ],
        )?;
        if self.object_id.is_nil() {
            return Err(Refusal::malformed("lease", "object_id", "nil"));
        }
        if self.object_version <= 0 {
            return Err(Refusal::malformed(
                "lease",
                "object_version",
                "not positive",
            ));
        }
        match call.version {
            Some(version) => first_difference(
                "request",
                &[("object_version", json!(version), json!(self.object_version))],
            ),
            None => Ok(()),
        }
    }

    fn check_bounds(&self, whole_stream: bool) -> Result<()> {
        check_lease_bounds((self.size, self.offset, self.length), whole_stream, OBJECT_LIMIT, RANGE_BYTES)
            .map_err(|(field, expected, got)| Refusal::mismatch("bounds", field, expected, got))
    }

    pub(super) fn end(&self) -> u64 {
        self.offset + self.length
    }

    fn selector(&self) -> LeaseSelector<'_> {
        LeaseSelector {
            project_id: &self.project_id,
            attachment_id: &self.id,
            representation: &self.representation,
            object_version: self.object_version,
        }
    }

    /// Refuse an unsigned lease with its affected selector and valid next step,
    /// including for 0-byte objects where `length == 0` would otherwise return `Ok(0)`.
    pub(super) fn check_transfer_available(&self, data: &Value) -> Result<()> {
        let Err(mut refusal) = unsigned_reason(data) else {
            return Ok(());
        };
        enrich_transfer_unavailable(&mut refusal.details, &self.selector(), (self.offset, self.length), data);
        Err(refusal)
    }

    /// Every later lease of one read must name the bytes of the first lease.
    pub(super) fn check_same_object(&self, other: &Self) -> Result<()> {
        first_difference(
            "same_object",
            &[
                ("object_id", json!(self.object_id), json!(other.object_id)),
                (
                    "object_version",
                    json!(self.object_version),
                    json!(other.object_version),
                ),
                (
                    "representation",
                    json!(self.representation),
                    json!(other.representation),
                ),
                ("size", json!(self.size), json!(other.size)),
                ("sha256", json!(self.sha256), json!(other.sha256)),
            ],
        )
    }

    async fn next_chunk(
        &self,
        reply: &mut Response,
        status: Option<u16>,
        offset: u64,
    ) -> Result<Option<impl AsRef<[u8]>>> {
        reply.chunk().await.map_err(|error| {
            let (kind, err_status) = classify_reqwest_error(&error);
            body_refusal(
                kind,
                err_status.or(status),
                offset - self.offset,
                self.length,
            )
        })
    }

    fn checked_end(&self, offset: u64, len: usize, status: Option<u16>) -> Result<u64> {
        offset
            .checked_add(len as u64)
            .filter(|end| *end <= self.end())
            .ok_or_else(|| body_refusal("body_overflow", status, offset - self.offset, self.length))
    }

    pub(super) async fn copy(
        &self,
        broker: &mut impl Broker,
        data: &Value,
        output: &mut Output,
    ) -> Result<u64> {
        self.check_transfer_available(data)?;
        if self.length == 0 {
            return Ok(0);
        }
        broker.verify().await.map_err(binding_error)?;
        let mut reply = self.get(broker, &data["transfer"]).await?;
        let status = Some(reply.status().as_u16());
        let mut offset = self.offset;
        while let Some(chunk) = self.next_chunk(&mut reply, status, offset).await? {
            let chunk = chunk.as_ref();
            let end = self.checked_end(offset, chunk.len(), status)?;
            output.append(offset, chunk).await?;
            offset = end;
        }
        if offset != self.end() {
            return Err(body_refusal(
                "body_truncated",
                status,
                offset - self.offset,
                self.length,
            ));
        }
        Ok(offset)
    }

    async fn get(&self, broker: &impl Broker, transfer: &Value) -> Result<Response> {
        let url = signed_url(&transfer["url"], |url| broker.permits_fixture_url(url)).ok_or_else(
            || {
                Refusal::malformed(
                    "transfer",
                    "transfer.url",
                    "absent or not a signed object URL",
                )
            },
        )?;
        let fields = transfer["headers"]
            .as_object()
            .ok_or_else(|| Refusal::malformed("transfer", "transfer.headers", "absent"))?;
        let grant = grant_header(fields)?;
        let ranged = fields.contains_key("range");
        let range = format!("bytes={}-{}", self.offset, self.end() - 1);
        self.check_headers(fields, ranged, &range)?;
        // The object client trusts the configured roots, forbids redirects and sends
        // no API bearer. Only the exact signed range (if any) and grant cross to the object edge.
        let mut request = broker
            .object_client()
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header("x-checklist-grant", grant);
        if ranged {
            request = request.header(header::RANGE, range);
        }
        let response = send(request).await.map_err(|error| {
            let (kind, status) = classify_client_error(&error);
            Refusal::transfer("request", kind, status)
        })?;
        check_transfer_response(&response, ranged, self.offset, self.length, self.size)?;
        Ok(response)
    }

    fn check_headers(&self, fields: &Map<String, Value>, ranged: bool, range: &str) -> Result<()> {
        let valid = if ranged {
            fields.len() == 2 && fields.get("range").and_then(Value::as_str) == Some(range)
        } else {
            fields.len() == 1 && self.offset == 0 && self.length == self.size
        };
        if valid {
            return Ok(());
        }
        // Header names and the range are not secret; the grant value is never echoed.
        let (expected, got) =
            transfer_header_mismatch(fields, ranged, range, (self.offset, self.length, self.size));
        Err(Refusal::mismatch("transfer", "transfer.headers", expected, got))
    }
}

fn grant_header(fields: &Map<String, Value>) -> Result<header::HeaderValue> {
    let mut grant = fields
        .get("x-checklist-grant")
        .and_then(Value::as_str)
        .filter(|token| canonical_id(token).is_ok())
        .and_then(|token| header::HeaderValue::from_str(token).ok())
        .ok_or_else(|| {
            Refusal::malformed(
                "transfer",
                "transfer.headers.x-checklist-grant",
                "absent or not a canonical grant ID",
            )
        })?;
    grant.set_sensitive(true);
    Ok(grant)
}

impl Download {
    pub(super) async fn acquire(
        &self,
        broker: &mut impl Broker,
        (offset, length): (u64, u64),
        exact: &Lease,
        deadline: tokio::time::Instant,
    ) -> Result<Value> {
        let args = json!({
            "project_id":self.project, "attachment_id":self.attachment,
            "representation":exact.representation, "offset":offset, "length":length,
            "object_version":exact.object_version
        });
        let mut reply = range_lease::send(broker, &args, deadline).await?;
        // A refused lease is never lease data.
        if reply["command_outcome"] != "succeeded" || reply.get("error").is_some() {
            return Err(Refusal {
                code: LEASE_REFUSED,
                details: lease_refusal_details(&reply, exact, offset, length),
            });
        }
        Ok(std::mem::take(&mut reply["data"]))
    }
}

fn lease_refusal_details(reply: &Value, exact: &Lease, offset: u64, length: u64) -> Value {
    evidence_wire::lease_refusal_details(reply, &exact.selector(), offset, length)
}

#[path = "range_lease.rs"]
mod range_lease;

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lease_cl562_tests.rs"]
mod cl562_tests;
