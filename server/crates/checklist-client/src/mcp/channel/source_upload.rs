use super::{
    StagedFile,
    source::{CaptureFailure, receipt_failure, refusal, stage_failure},
};
use crate::commands::{Digest, Error, Session};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, RequestBuilder, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use tokio::time::Instant;
use uuid::Uuid;

const SOURCE_LIMIT: u64 = 1024 * 1024 * 1024; // The server's `source_capture` object limit.

pub(super) struct StagedCapture {
    pub(super) size: u64,
    pub(super) digest: Digest,
    file: StagedFile,
    details: Value,
}

impl StagedCapture {
    pub(super) fn from_file(file: StagedFile, details: Value) -> Result<Self, CaptureFailure> {
        let size = details["bytes"]
            .as_u64()
            .filter(|size| (1..=SOURCE_LIMIT).contains(size))
            .ok_or_else(|| refusal("SOURCE_LIMIT_EXCEEDED"))?;
        if file.metadata().map_err(stage_failure)?.len() != size {
            return Err(refusal("SOURCE_CHANGED"));
        }
        let digest = serde_json::from_value(details["archive_sha256"].clone())
            .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))?;
        Ok(Self {
            size,
            digest,
            file,
            details,
        })
    }

    pub(super) fn into_upload(self, request: RequestBuilder) -> (RequestBuilder, Value) {
        let request = request
            .header(header::CONTENT_LENGTH, self.size)
            .body(self.file.into_body());
        (request, self.details)
    }
}

#[derive(Deserialize, PartialEq)]
pub(super) struct SourceObject {
    #[serde(rename = "object_id")]
    pub(super) id: Uuid,
    #[serde(rename = "object_version")]
    pub(super) version: i64,
    size: u64,
    sha256: Digest,
}

pub(super) async fn upload_source(
    session: &Session,
    project: &str,
    task: &str,
    staged: StagedCapture,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(SourceObject, Value), CaptureFailure> {
    let path = ["v1", "projects", project, "uploads"];
    let size = staged.size;
    let reserve = upload_command(session, &path, json!({
        "task_id":task,"kind":"source_capture","name":"source.archive","size":size,"sha256":staged.digest
    }), check).await?;
    if reserve["command_outcome"] != "succeeded" {
        return Err(receipt_failure(&reserve, "SOURCE_UPLOAD_REFUSED"));
    }
    let data = &reserve["data"];
    let object: SourceObject =
        serde_json::from_value(data.clone()).map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
    if object.size != size
        || object.sha256 != staged.digest
        || object.version != 1
        || object.id.is_nil()
    {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }
    let upload_id = data["upload_id"]
        .as_str()
        .filter(|id| crate::commands::canonical_id(id).is_ok())
        .ok_or_else(|| refusal("SOURCE_UPLOAD_REFUSED"))?;
    let request = transfer_request(session, &data["transfer"], size, object.sha256)?;
    let (put, details) = staged.into_upload(request);
    if !check
        .send(crate::commands::send(put))
        .await?
        .status()
        .is_success()
    {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }

    let commit = complete_upload(session, project, upload_id, deadline, check).await?;
    let published: SourceObject =
        serde_json::from_value(commit).map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
    if published != object {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }
    Ok((published, details))
}

pub(super) async fn complete_upload(
    session: &Session,
    project: &str,
    upload: &str,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let path = ["v1", "projects", project, "uploads", upload, "commit"];
    let mut commit = upload_command(session, &path, json!({}), check).await?;
    if commit["command_outcome"] == "accepted" {
        let operation = commit["operation_id"]
            .as_str()
            .filter(|id| crate::commands::canonical_id(id).is_ok())
            .ok_or_else(|| refusal("SOURCE_UPLOAD_REFUSED"))?;
        let wait = deadline.saturating_duration_since(Instant::now());
        let request = session.operation_request(operation, Some(project), Some(wait))?;
        let terminal = check
            .send(crate::commands::read_issuer_reply(request))
            .await?;
        if terminal["command_id"] != commit["command_id"] {
            return Err(refusal("SOURCE_UPLOAD_REFUSED"));
        }
        commit = terminal;
    }
    if commit["command_outcome"] != "succeeded" || commit["data"]["state"] != "published" {
        return Err(receipt_failure(&commit, "SOURCE_UPLOAD_REFUSED"));
    }
    Ok(commit["data"].clone())
}

pub(super) async fn upload_command(
    session: &Session,
    path: &[&str],
    args: Value,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let admission = check.send(session.admit()).await?;
    let mut proof = header::HeaderValue::from_str(admission.proof())
        .map_err(|_| Error::Protocol("invalid server command admission"))?;
    proof.set_sensitive(true);
    let request = session
        .request(Method::POST, path)
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", proof);
    let request = crate::commands::with_json(request, &args)?;
    let reply = check
        .send(crate::commands::read_issuer_reply(request))
        .await?;
    if crate::commands::known_outcome(&reply, admission.command_id).is_none()
        && !(reply.get("command_id").is_none() && reply["error"].is_object())
    {
        return Err(Error::Protocol("invalid upload command receipt"));
    }
    Ok(reply)
}

pub(super) fn transfer_request(
    session: &Session,
    transfer: &Value,
    size: u64,
    digest: Digest,
) -> Result<RequestBuilder, CaptureFailure> {
    let refused = || refusal("SOURCE_UPLOAD_REFUSED");
    let url = transfer["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.query().is_some()
        })
        .ok_or_else(refused)?;
    let headers = transfer["headers"].as_object().ok_or_else(refused)?;
    let length = size.to_string();
    let checksum = STANDARD.encode(digest.as_bytes());
    let grant = headers
        .get("x-checklist-grant")
        .and_then(Value::as_str)
        .filter(|grant| crate::commands::canonical_id(grant).is_ok())
        .ok_or_else(refused)?;
    if headers.len() != 3
        || headers.get("content-length").and_then(Value::as_str) != Some(&length)
        || headers.get("x-amz-checksum-sha256").and_then(Value::as_str) != Some(&checksum)
    {
        return Err(refused());
    }
    // Use the configured roots and no-redirect policy without the agent bearer.
    let mut grant = header::HeaderValue::from_str(grant).map_err(|_| refused())?;
    grant.set_sensitive(true);
    Ok(session
        .server
        .client
        .put(url)
        .header("x-amz-checksum-sha256", checksum)
        .header("x-checklist-grant", grant))
}

#[cfg(test)]
mod tests;
