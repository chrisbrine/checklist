use super::{
    StagedFile,
    source::{CaptureFailure, receipt_failure, refusal, stage_failure},
};
use crate::commands::mcp::transfer_commit::{CommitRetry, IN_FLIGHT, in_flight};
use crate::commands::{Admission, Digest, Error, Session};
use checklist_client_transport::{object, source::failure::limit_exceeded};
use checklist_domain::source_capture::{MAX_SOURCE_BYTES as SOURCE_LIMIT, SourceLimitDetails};
use reqwest::{Method, RequestBuilder, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

pub(super) struct StagedCapture {
    pub(super) size: u64,
    pub(super) digest: Digest,
    file: StagedFile,
    details: Value,
}

impl StagedCapture {
    pub(super) fn from_file(file: StagedFile, details: Value) -> Result<Self, CaptureFailure> {
        let raw_size = details["bytes"].as_u64();
        let size = raw_size
            .filter(|size| (1..=SOURCE_LIMIT).contains(size))
            .ok_or_else(|| limit_exceeded(SourceLimitDetails::archive_bytes(raw_size.unwrap_or(0), SOURCE_LIMIT)))?;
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

pub(super) struct UploadedSource {
    pub(super) commit: UploadCommit,
    pub(super) details: Value,
    pub(super) expected: SourceObject,
}

impl UploadedSource {
    pub(super) async fn publish(
        &self,
        session: &Session,
        project: &str,
        deadline: Instant,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<SourceObject, CaptureFailure> {
        let data = self
            .commit
            .publish(session, project, deadline, check)
            .await?;
        let published =
            serde_json::from_value(data).map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
        if published != self.expected {
            return Err(refusal("SOURCE_UPLOAD_REFUSED"));
        }
        Ok(published)
    }
}

pub(super) async fn prepare_source_upload(
    session: &Session,
    project: &str,
    task: &str,
    staged: StagedCapture,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(UploadedSource, Option<RequestBuilder>), CaptureFailure> {
    let path = ["v1", "projects", project, "uploads"];
    let size = staged.size;
    let reserve = object_command(session, &path, json!({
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
    let commit = UploadCommit::prepare(session, upload_id, check).await?;
    let (put, details) = if data["staged_recovery"] == true && data.get("transfer").is_none() {
        (None, staged.details)
    } else {
        let request = transfer_request(
            session,
            &data["transfer"],
            size,
            object.sha256,
            Some(deadline),
        )?;
        let (put, details) = staged.into_upload(request);
        (Some(put), details)
    };
    let upload = UploadedSource {
        commit,
        details,
        expected: object,
    };
    Ok((upload, put))
}

pub(super) async fn send_put(
    request: RequestBuilder,
    code: &'static str,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(), CaptureFailure> {
    let status = check.send(crate::commands::send(request)).await?.status();
    if status.is_success() {
        return Ok(());
    }
    Err(CaptureFailure::PutRefused(code, status))
}

pub(super) async fn complete_upload(
    session: &Session,
    project: &str,
    upload: &str,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let commit = UploadCommit::prepare(session, upload, check).await?;
    match commit.publish(session, project, deadline, check).await {
        Err(CaptureFailure::InFlight(_)) => Err(refusal(IN_FLIGHT)),
        Err(CaptureFailure::Upstream(Error::Unknown(_))) => Err(Error::Network.into()),
        result => result,
    }
}

pub(super) struct UploadCommit {
    upload: String,
    admission: Admission,
}

impl UploadCommit {
    pub(super) async fn prepare(
        session: &Session,
        upload: &str,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Self, Error> {
        let admission = check.send(session.admit()).await?;
        Ok(Self {
            upload: upload.into(),
            admission,
        })
    }

    fn id(&self) -> Uuid {
        self.admission.command_id
    }

    async fn publish(
        &self,
        session: &Session,
        project: &str,
        deadline: Instant,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, CaptureFailure> {
        let path = ["v1", "projects", project, "uploads", &self.upload, "commit"];
        let mut commit = self.send(session, &path, check).await?;
        let mut retry = CommitRetry::new(deadline);
        while self.in_flight(&commit) && retry.ready().await {
            let attempt = self.send(session, &path, check);
            match timeout_at(retry.cutoff, attempt).await {
                Ok(result) => commit = result?,
                Err(_) => break,
            }
        }
        if commit["command_outcome"] == "accepted" {
            commit = self
                .wait(session, project, deadline, &commit, check)
                .await?;
        }
        if self.in_flight(&commit) || commit["command_outcome"] == "accepted" {
            return Err(CaptureFailure::InFlight(self.id()));
        }
        if commit["command_outcome"] != "succeeded" || commit["data"]["state"] != "published" {
            return Err(receipt_failure(&commit, "SOURCE_UPLOAD_REFUSED"));
        }
        Ok(commit["data"].clone())
    }

    async fn send(
        &self,
        session: &Session,
        path: &[&str],
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, Error> {
        let reply = admitted_object_command(session, path, &json!({}), &self.admission, check)
            .await
            .map_err(|error| self.commit_error(error))?;
        if reply.get("command_id").is_none()
            && matches!(
                reply["error"]["code"].as_str(),
                Some(
                    "OBJECT_WORK_BUSY"
                        | "OBJECT_STORE_UNAVAILABLE"
                        | "STORE_UNAVAILABLE"
                        | "STORE_FENCED"
                )
            )
        {
            return Err(Error::Unknown(self.id()));
        }
        Ok(reply)
    }

    fn in_flight(&self, reply: &Value) -> bool {
        // The upload commit route can return this conflict before writing a receipt.
        in_flight(reply, self.id())
            || reply.get("command_id").is_none()
                && reply.get("command_outcome").is_none()
                && reply["error"]["code"] == IN_FLIGHT
    }

    async fn wait(
        &self,
        session: &Session,
        project: &str,
        deadline: Instant,
        commit: &Value,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, CaptureFailure> {
        let operation = commit["operation_id"]
            .as_str()
            .filter(|id| crate::commands::canonical_id(id).is_ok())
            .ok_or_else(|| refusal("SOURCE_UPLOAD_REFUSED"))?;
        let wait = deadline.saturating_duration_since(Instant::now());
        let request = session.operation_request(operation, Some(project), Some(wait))?;
        let terminal = check
            .send(crate::commands::read_issuer_reply(request))
            .await
            .map_err(|error| self.commit_error(error))?;
        if crate::commands::known_outcome(&terminal, self.id()).is_none() {
            return Err(Error::Unknown(self.id()).into());
        }
        Ok(terminal)
    }

    fn commit_error(&self, error: Error) -> Error {
        if error.uncertain() {
            Error::Unknown(self.id())
        } else {
            error
        }
    }
}

pub(super) async fn object_command(
    session: &Session,
    path: &[&str],
    args: Value,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let admission = check.send(session.admit()).await?;
    admitted_object_command(session, path, &args, &admission, check).await
}

pub(super) async fn admitted_object_command(
    session: &Session,
    path: &[&str],
    args: &Value,
    admission: &Admission,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let request = object::command_request(session.request(Method::POST, path), args, admission)?;
    let reply = check
        .send(crate::commands::read_issuer_reply(request))
        .await?;
    object::command_result(reply, admission.command_id)
}

pub(super) fn transfer_request(
    session: &Session,
    transfer: &Value,
    size: u64,
    digest: Digest,
    source_deadline: Option<Instant>,
) -> Result<RequestBuilder, CaptureFailure> {
    let client = if source_deadline.is_some() {
        &session.server().clients().object
    } else {
        &session.server().clients().pooled
    };
    let request = object::upload(client, transfer, size, digest, |url| {
        fixture_transfer_url(session, url)
    })
    .map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
    let Some(deadline) = source_deadline else {
        return Ok(request);
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(refusal("SOURCE_CAPTURE_TIMEOUT"));
    }
    Ok(request.timeout(remaining))
}

pub(super) fn fixture_transfer_url(session: &Session, url: &Url) -> bool {
    cfg!(test)
        && url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.origin() == session.server().url().origin()
}

#[cfg(test)]
mod tests;
