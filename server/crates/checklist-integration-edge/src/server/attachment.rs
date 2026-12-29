//! Bounded streaming attachment sink and managed-object upload path (`checklist-object-operations`).
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use checklist_domain::identity::Digest;
use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, AttachmentDownloadRequest, AttachmentSink, DownloadedAttachment,
    ExternalAttachmentRef, ExternalScope, SourceError, SourceFuture,
};
use checklist_object_operations::backend::{CHECKSUM_HEADER, GRANT_HEADER, Locator, checksum};
use reqwest::{
    Client,
    header::{AUTHORIZATION, CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue},
};
use ring::digest;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    client::parse_internal_url, egress::EgressRequest, error::EdgeError,
    protocol::ManagedAttachmentTarget, server::dispatch::DispatchCtx,
};

const BUDGET_UNIT_BYTES: usize = 1024 * 1024;
const BUDGET_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
type Permits = Vec<OwnedSemaphorePermit>;

pub(crate) struct ManagedAttachmentSink {
    filename: String,
    max_bytes: u64,
    retain_bytes: bool,
    buffer: Vec<u8>,
    bytes_written: u64,
    hasher: digest::Context,
    finished: bool,
    budget: Option<Arc<Semaphore>>,
    reserved_units: usize,
    held_permits: Permits,
}
impl ManagedAttachmentSink {
    pub(crate) fn new(
        filename: impl Into<String>,
        max_bytes: u64,
        retain_bytes: bool,
        budget: Option<Arc<Semaphore>>,
    ) -> Self {
        Self {
            filename: filename.into(),
            max_bytes: max_bytes.min(ATTACHMENT_MAX_BYTES),
            retain_bytes,
            buffer: Vec::new(),
            bytes_written: 0,
            hasher: digest::Context::new(&digest::SHA256),
            finished: false,
            budget,
            reserved_units: 0,
            held_permits: Vec::new(),
        }
    }
    #[cfg(test)]
    pub(crate) fn buffer_capacity(&self) -> usize {
        self.buffer.capacity()
    }
    async fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), SourceError> {
        let next = self.bytes_written.saturating_add(chunk.len() as u64);
        if next > self.max_bytes {
            return Err(SourceError::AttachmentTooLarge {
                filename: self.filename.clone(),
                max_bytes: self.max_bytes,
                observed_bytes: Some(next),
            });
        }
        if self.retain_bytes && !chunk.is_empty() {
            self.reserve_budget_and_capacity(next as usize).await?;
            self.buffer.extend_from_slice(chunk);
        }
        self.hasher.update(chunk);
        self.bytes_written = next;
        Ok(())
    }
    async fn reserve_budget_and_capacity(&mut self, next_len: usize) -> Result<(), SourceError> {
        let needed = next_len.div_ceil(BUDGET_UNIT_BYTES);
        let unavail = |m: &str| SourceError::ProviderUnreachable {
            status: None,
            message: m.into(),
        };
        if needed > self.reserved_units
            && let Some(sem) = &self.budget
        {
            let delta = u32::try_from(needed - self.reserved_units).unwrap_or(u32::MAX);
            let fut = Arc::clone(sem).acquire_many_owned(delta);
            let p = tokio::time::timeout(BUDGET_WAIT_TIMEOUT, fut)
                .await
                .map_err(|_| unavail("attachment buffer memory budget busy"))?
                .map_err(|_| unavail("attachment buffer memory budget closed"))?;
            self.held_permits.push(p);
            self.reserved_units = needed;
        }
        if self.buffer.capacity() < next_len {
            let cap = self.buffer.capacity().max(8192).saturating_mul(2);
            let target = cap.max(next_len).min(self.max_bytes as usize);
            let extra = target.saturating_sub(self.buffer.len());
            self.buffer
                .try_reserve_exact(extra)
                .map_err(|_| unavail("attachment buffer memory exhausted"))?;
        }
        Ok(())
    }
    fn finalize_digest(self) -> Result<([u8; 32], u64, Vec<u8>, Permits), EdgeError> {
        if !self.finished {
            return Err(EdgeError::AttachmentUploadFailed(
                "attachment stream did not finish cleanly",
            ));
        }
        let sha: [u8; 32] = self
            .hasher
            .finish()
            .as_ref()
            .try_into()
            .map_err(|_| EdgeError::Internal("SHA-256 digest length mismatch"))?;
        Ok((sha, self.bytes_written, self.buffer, self.held_permits))
    }
}
impl AttachmentSink for ManagedAttachmentSink {
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>> {
        Box::pin(self.push_chunk(chunk))
    }
    fn finish(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        Box::pin(async move {
            self.finished = true;
            Ok(())
        })
    }
}
pub(crate) async fn execute_attachment_download(
    d: &DispatchCtx<'_>,
    target: (&ExternalScope, &ExternalAttachmentRef),
    opts: (u64, &ManagedAttachmentTarget, bool),
) -> Result<(DownloadedAttachment, Vec<u8>), EdgeError> {
    let (cap, dest, use_egress) = (opts.0.min(ATTACHMENT_MAX_BYTES), opts.1, opts.2);
    let retain = !matches!(dest, ManagedAttachmentTarget::BoundedDigestOnly);
    let (dl, sha, payload, _permits) =
        download_attachment_payload(d, target, (cap, use_egress, retain)).await?;
    if let ManagedAttachmentTarget::PresignedUpload {
        upload_url,
        headers,
        bucket,
        key,
    } = dest
    {
        let loc = (bucket.as_deref(), key.as_deref());
        upload_to_managed_target(
            &d.service.internal_upload_client,
            upload_url,
            headers,
            loc,
            (&sha, payload),
        )
        .await?;
        return Ok((dl, Vec::new()));
    }
    Ok((dl, payload))
}
async fn download_attachment_payload(
    d: &DispatchCtx<'_>,
    (scope, att): (&ExternalScope, &ExternalAttachmentRef),
    (cap, use_egress, retain): (u64, bool, bool),
) -> Result<(DownloadedAttachment, [u8; 32], Vec<u8>, Permits), EdgeError> {
    let budget = retain.then(|| Arc::clone(&d.service.attachment_buffer_budget));
    let mut sink = ManagedAttachmentSink::new(att.filename.clone(), cap, retain, budget);
    let mut dl = if use_egress {
        download_via_egress(d, scope, att, cap, &mut sink).await?
    } else {
        let req = AttachmentDownloadRequest {
            scope,
            attachment: att,
            max_bytes: cap,
        };
        d.source
            .download_attachment(d.req_ctx, d.cred, req, &mut sink)
            .await?
    };
    let (sha, bytes_written, payload, permits) = sink.finalize_digest()?;
    let sha_hex = Digest::from_slice(&sha)
        .map_err(|_| EdgeError::Internal("invalid SHA-256"))?
        .to_string();
    (dl.bytes_written, dl.sha256_hex) = (bytes_written, Some(sha_hex));
    Ok((dl, sha, payload, permits))
}
async fn download_via_egress(
    d: &DispatchCtx<'_>,
    scope: &ExternalScope,
    att: &ExternalAttachmentRef,
    cap: u64,
    sink: &mut ManagedAttachmentSink,
) -> Result<DownloadedAttachment, EdgeError> {
    let mut req = EgressRequest::get(att.download_url.clone(), d.req_ctx.correlation_id.clone());
    (req.max_response_bytes, req.configured_host, req.scope_key) = (
        cap,
        Some(d.req_ctx.host.clone()),
        Some(scope.canonical_id.clone()),
    );
    if att.requires_provider_auth {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", d.cred.secret()))
            .map_err(|_| EdgeError::BadRequest("invalid provider credential header"))?;
        auth.set_sensitive(true);
        req.headers.insert(AUTHORIZATION, auth);
    }
    d.service
        .egress
        .stream_attachment(
            d.manifest,
            req,
            &att.filename,
            sink,
            &d.service.rate_limiter,
        )
        .await
        .map_err(EdgeError::from)
}
async fn upload_to_managed_target(
    client: &Client,
    upload_url: &str,
    extra: &BTreeMap<String, String>,
    loc: (Option<&str>, Option<&str>),
    (sha_bytes, payload): (&[u8; 32], Vec<u8>),
) -> Result<(), EdgeError> {
    let url = parse_internal_url(upload_url, true)
        .map_err(|()| EdgeError::BadRequest("managed upload URL must use https"))?;
    match loc {
        (Some(b), Some(k)) => validate_staging_locator(b, k, url.path())?,
        (None, None) => {}
        _ => {
            return Err(EdgeError::BadRequest(
                "managed upload locator requires both bucket and key",
            ));
        }
    }
    let headers = build_managed_upload_headers(extra, payload.len() as u64, &checksum(sha_bytes))?;
    let resp = client
        .put(url)
        .headers(headers)
        .body(payload)
        .send()
        .await
        .map_err(|_| EdgeError::AttachmentUploadFailed("managed object upload transport failed"))?;
    resp.status()
        .is_success()
        .then_some(())
        .ok_or(EdgeError::AttachmentUploadFailed(
            "managed object upload was refused",
        ))
}
fn validate_staging_locator(bucket: &str, key: &str, url_path: &str) -> Result<(), EdgeError> {
    let loc = Locator::new(bucket, key).map_err(|_| EdgeError::BadRequest("bad locator"))?;
    (loc.staging_upload().is_some() && loc.route_matches(url_path))
        .then_some(())
        .ok_or(EdgeError::BadRequest("upload URL mismatches locator"))
}
fn build_managed_upload_headers(
    extra: &BTreeMap<String, String>,
    byte_len: u64,
    sum: &str,
) -> Result<HeaderMap, EdgeError> {
    let mut h = HeaderMap::new();
    for (k, v) in extra {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| EdgeError::BadRequest("invalid managed upload header name"))?;
        let mut val = HeaderValue::from_str(v)
            .map_err(|_| EdgeError::BadRequest("invalid managed upload header value"))?;
        if name.as_str().eq_ignore_ascii_case(CHECKSUM_HEADER) && v != sum {
            return Err(EdgeError::AttachmentUploadFailed("digest mismatch"));
        }
        if name.as_str().eq_ignore_ascii_case(GRANT_HEADER) {
            val.set_sensitive(true);
        }
        h.insert(name, val);
    }
    let cl = HeaderValue::from_str(&byte_len.to_string())
        .map_err(|_| EdgeError::Internal("invalid content length"))?;
    let ck = HeaderValue::from_str(sum).map_err(|_| EdgeError::Internal("invalid checksum"))?;
    h.insert(CONTENT_LENGTH, cl);
    h.insert(HeaderName::from_static(CHECKSUM_HEADER), ck);
    Ok(h)
}
