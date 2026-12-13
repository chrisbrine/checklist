use super::{
    Broker, Download, OBJECT_LIMIT, Result, binding_error,
    bytes::Output,
    refusal::{Refusal, first_difference},
};
use crate::{
    command::{Admission, canonical_id},
    http::send,
    object::signed_url,
    transfer_commit::{AttachmentRetry, unavailable_lease},
};
use checklist_domain::identity::Digest;
use reqwest::{Response, StatusCode, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) const RANGE_BYTES: u64 = 8 * 1024 * 1024;
const TRANSFER_FAILED: &str = "ATTACHMENT_TRANSFER_FAILED";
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
        let range_limit = if whole_stream { self.size } else { RANGE_BYTES };
        let limits = [
            ("size", OBJECT_LIMIT, self.size),
            ("offset", self.size, self.offset),
            ("length", range_limit, self.length),
            ("length", self.size.saturating_sub(self.offset), self.length),
        ];
        if let Some((field, max, got)) = limits.iter().find(|(_, max, got)| got > max) {
            return Err(Refusal::mismatch(
                "bounds",
                field,
                json!({"max":max}),
                json!(got),
            ));
        }
        if self.length == 0 && self.size != 0 {
            return Err(Refusal::mismatch(
                "bounds",
                "length",
                json!({"min":1}),
                json!(0),
            ));
        }
        Ok(())
    }

    pub(super) fn end(&self) -> u64 {
        self.offset + self.length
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

    pub(super) async fn copy(
        &self,
        broker: &mut impl Broker,
        data: &Value,
        output: &mut Output,
    ) -> Result<u64> {
        if self.length == 0 {
            return Ok(0);
        }
        broker.verify().await.map_err(binding_error)?;
        let mut reply = self.get(broker, &data["transfer"]).await?;
        let mut offset = self.offset;
        while let Some(chunk) = reply.chunk().await.map_err(|_| TRANSFER_FAILED)? {
            let end = offset
                .checked_add(chunk.len() as u64)
                .filter(|end| *end <= self.end())
                .ok_or(TRANSFER_FAILED)?;
            output.append(offset, &chunk).await?;
            offset = end;
        }
        if offset != self.end() {
            return Err(TRANSFER_FAILED.into());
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
        let response = send(request).await.map_err(|_| TRANSFER_FAILED)?;
        self.check_response(&response, ranged)?;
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
        let names: Vec<&String> = fields.keys().collect();
        let expected = if ranged {
            json!({"names":["range","x-checklist-grant"],"range":range})
        } else {
            json!({"names":["x-checklist-grant"],"offset":0,"length":self.size})
        };
        let got = json!({"names":names,"range":fields.get("range"),
            "offset":self.offset,"length":self.length});
        Err(Refusal::mismatch(
            "transfer",
            "transfer.headers",
            expected,
            got,
        ))
    }

    fn check_response(&self, response: &Response, ranged: bool) -> Result<()> {
        let expected_status = if ranged {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        let expected_range =
            ranged.then(|| format!("bytes {}-{}/{}", self.offset, self.end() - 1, self.size));
        let range_ok = match expected_range {
            Some(expected) => response
                .headers()
                .get(header::CONTENT_RANGE)
                .is_some_and(|v| v == expected.as_str()),
            None => response.headers().get(header::CONTENT_RANGE).is_none(),
        };
        if response.status() != expected_status
            || response.content_length() != Some(self.length)
            || !range_ok
            || response
                .headers()
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .any(|value| value != "identity")
        {
            return Err(TRANSFER_FAILED.into());
        }
        Ok(())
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
    /// Acquire a later range lease. A stored lease whose transfer could not be
    /// signed is replayed under the same admitted command ID, as for the first.
    pub(super) async fn acquire(
        &self,
        broker: &mut impl Broker,
        (offset, length): (u64, u64),
        exact: &Lease,
        deadline: Instant,
    ) -> Result<Value> {
        let args = json!({
            "project_id":self.project, "attachment_id":self.attachment,
            "representation":exact.representation, "offset":offset, "length":length,
            "object_version":exact.object_version
        });
        let admission = broker.admit().await.map_err(|_| LEASE_REFUSED)?;
        let mut reply = send_lease(broker, &args, &admission).await?;
        let mut retry = AttachmentRetry::read(deadline);
        while unavailable_lease(&reply, admission.command_id) && retry.ready().await {
            reply = send_lease(broker, &args, &admission).await?;
        }
        // A refusal can carry a succeeded command outcome (an unavailable receipt
        // projection). It is a refused lease, never lease data.
        if reply["command_outcome"] != "succeeded" || reply.get("error").is_some() {
            return Err(Refusal {
                code: LEASE_REFUSED,
                details: json!({"server_error":reply["error"]["code"],
                    "command_id":reply["command_id"]}),
            });
        }
        Ok(std::mem::take(&mut reply["data"]))
    }
}

async fn send_lease(broker: &mut impl Broker, args: &Value, admission: &Admission) -> Result<Value> {
    broker
        .admitted_command("attachment_read", args, admission)
        .await
        .map_err(|_| LEASE_REFUSED.into())
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
