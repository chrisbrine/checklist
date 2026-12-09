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
    length: u64,
    pub(super) sha256: Digest,
}

impl Lease {
    pub(super) fn parse(data: &Value, call: &Download) -> Result<Self> {
        let lease: Self = serde_json::from_value(data.clone()).map_err(|_| LEASE_MISMATCH)?;
        let representation = lease.representation == call.representation
            || (call.representation == "preview" && lease.representation == "original");
        if !representation
            || lease.id != call.attachment
            || lease.project_id != call.project
            || lease.object_id.is_nil()
            || lease.object_version <= 0
            || call
                .version
                .is_some_and(|version| lease.object_version != version)
            || lease.size > OBJECT_LIMIT
            || lease.offset > lease.size
            || lease.length > RANGE_BYTES
            || lease.length > lease.size - lease.offset
            || (lease.length == 0 && lease.size != 0)
        {
            return Err(LEASE_MISMATCH);
        }
        Ok(lease)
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
        let headers = &transfer["headers"];
        let range = format!("bytes={}-{}", self.offset, self.end() - 1);
        let token = headers["x-checklist-grant"]
            .as_str()
            .filter(|token| canonical_id(token).is_ok())
            .ok_or(LEASE_MISMATCH)?;
        if headers.as_object().is_none_or(|fields| fields.len() != 2) || headers["range"] != range {
            return Err(LEASE_MISMATCH);
        }
        let mut grant = header::HeaderValue::from_str(token).map_err(|_| LEASE_MISMATCH)?;
        grant.set_sensitive(true);
        // The object client trusts the configured roots, forbids redirects and sends
        // no API bearer. Only the exact signed range and grant cross to the object edge.
        let request = broker
            .object_client()
            .get(url)
            .header(header::RANGE, range)
            .header(header::ACCEPT_ENCODING, "identity")
            .header("x-checklist-grant", grant);
        let response = send(request).await.map_err(|_| TRANSFER_FAILED)?;
        let expected_range = format!("bytes {}-{}/{}", self.offset, self.end() - 1, self.size);
        if response.status() != StatusCode::PARTIAL_CONTENT
            || response.content_length() != Some(self.length)
            || response
                .headers()
                .get(header::CONTENT_RANGE)
                .is_none_or(|v| v != expected_range.as_str())
            || response
                .headers()
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .any(|value| value != "identity")
        {
            return Err(TRANSFER_FAILED);
        }
        Ok(response)
    }
}

impl Download {
    pub(super) async fn acquire(
        &self,
        broker: &mut impl Broker,
        offset: u64,
        exact: &Lease,
    ) -> Result<Value> {
        let args = json!({
            "project_id":self.project, "attachment_id":self.attachment,
            "representation":exact.representation, "offset":offset, "length":RANGE_BYTES,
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
