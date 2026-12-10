use super::{Broker, Download, OBJECT_LIMIT, Result, binding_error, bytes::Output};
use crate::{command::canonical_id, http::send, object::signed_url};
use checklist_domain::identity::Digest;
use reqwest::{Response, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const RANGE_BYTES: u64 = 8 * 1024 * 1024;
const LEASE_MISMATCH: &str = "ATTACHMENT_LEASE_MISMATCH";
const TRANSFER_FAILED: &str = "ATTACHMENT_TRANSFER_FAILED";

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
        let lease: Self = serde_json::from_value(data.clone()).map_err(|_| LEASE_MISMATCH)?;
        let whole_stream = lease.is_whole_stream(data);
        if !lease.matches_call(call) || !lease.bounds_valid(whole_stream) {
            return Err(LEASE_MISMATCH);
        }
        Ok(lease)
    }

    fn is_whole_stream(&self, data: &Value) -> bool {
        self.offset == 0
            && self.length == self.size
            && data["transfer"]["headers"]
                .as_object()
                .is_none_or(|fields| !fields.contains_key("range"))
    }

    fn matches_call(&self, call: &Download) -> bool {
        let representation = self.representation == call.representation
            || (call.representation == "preview" && self.representation == "original");
        representation
            && self.id == call.attachment
            && self.project_id == call.project
            && !self.object_id.is_nil()
            && self.object_version > 0
            && call
                .version
                .is_none_or(|version| self.object_version == version)
    }

    fn bounds_valid(&self, whole_stream: bool) -> bool {
        self.size <= OBJECT_LIMIT
            && self.offset <= self.size
            && (whole_stream || self.length <= RANGE_BYTES)
            && self.length <= self.size - self.offset
            && (self.length != 0 || self.size == 0)
    }

    pub(super) fn end(&self) -> u64 {
        self.offset + self.length
    }

    pub(super) fn same_object(&self, other: &Self) -> bool {
        self.object_id == other.object_id
            && self.object_version == other.object_version
            && self.representation == other.representation
            && self.size == other.size
            && self.sha256 == other.sha256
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
            return Err(TRANSFER_FAILED);
        }
        Ok(offset)
    }

    async fn get(&self, broker: &impl Broker, transfer: &Value) -> Result<Response> {
        let url = signed_url(&transfer["url"], |url| broker.permits_fixture_url(url))
            .ok_or(LEASE_MISMATCH)?;
        let fields = transfer["headers"].as_object().ok_or(LEASE_MISMATCH)?;
        let token = fields
            .get("x-checklist-grant")
            .and_then(Value::as_str)
            .filter(|token| canonical_id(token).is_ok())
            .ok_or(LEASE_MISMATCH)?;
        let ranged = fields.contains_key("range");
        let range = format!("bytes={}-{}", self.offset, self.end() - 1);
        if !self.headers_valid(fields, ranged, &range) {
            return Err(LEASE_MISMATCH);
        }
        let mut grant = header::HeaderValue::from_str(token).map_err(|_| LEASE_MISMATCH)?;
        grant.set_sensitive(true);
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

    fn headers_valid(
        &self,
        fields: &serde_json::Map<String, Value>,
        ranged: bool,
        range: &str,
    ) -> bool {
        if ranged {
            fields.len() == 2 && fields.get("range").and_then(Value::as_str) == Some(range)
        } else {
            fields.len() == 1 && self.offset == 0 && self.length == self.size
        }
    }

    fn check_response(&self, response: &Response, ranged: bool) -> Result<()> {
        let expected_status = if ranged {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        let expected_range = ranged
            .then(|| format!("bytes {}-{}/{}", self.offset, self.end() - 1, self.size));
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
            return Err(TRANSFER_FAILED);
        }
        Ok(())
    }
}

impl Download {
    pub(super) async fn acquire(
        &self,
        broker: &mut impl Broker,
        offset: u64,
        length: u64,
        exact: &Lease,
    ) -> Result<Value> {
        let args = json!({
            "project_id":self.project, "attachment_id":self.attachment,
            "representation":exact.representation, "offset":offset, "length":length,
            "object_version":exact.object_version
        });
        let mut reply = broker
            .command("attachment_read", args)
            .await
            .map_err(|_| "ATTACHMENT_LEASE_REFUSED")?;
        if reply["command_outcome"] != "succeeded" {
            return Err("ATTACHMENT_LEASE_REFUSED");
        }
        Ok(std::mem::take(&mut reply["data"]))
    }
}
