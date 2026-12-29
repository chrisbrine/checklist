//! Bounded streaming attachment sink and managed-object upload path (`checklist-object-operations`).

use std::collections::BTreeMap;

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

use crate::client::parse_internal_url;
use crate::egress::EgressRequest;
use crate::error::EdgeError;
use crate::protocol::ManagedAttachmentTarget;
use crate::server::dispatch::DispatchCtx;

/// Streaming `AttachmentSink` enforcing the 25 MiB cap on every chunk while computing SHA-256.
pub(crate) struct ManagedAttachmentSink {
    filename: String,
    max_bytes: u64,
    retain_bytes: bool,
    buffer: Vec<u8>,
    bytes_written: u64,
    hasher: digest::Context,
    finished: bool,
}

impl ManagedAttachmentSink {
    pub(crate) fn new(filename: impl Into<String>, max_bytes: u64, retain_bytes: bool) -> Self {
        Self {
            filename: filename.into(),
            max_bytes: max_bytes.min(ATTACHMENT_MAX_BYTES),
            retain_bytes,
            buffer: Vec::new(),
            bytes_written: 0,
            hasher: digest::Context::new(&digest::SHA256),
            finished: false,
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), SourceError> {
        let next_total = self.bytes_written.saturating_add(chunk.len() as u64);
        if next_total > self.max_bytes {
            return Err(SourceError::AttachmentTooLarge {
                filename: self.filename.clone(),
                max_bytes: self.max_bytes,
                observed_bytes: Some(next_total),
            });
        }
        self.hasher.update(chunk);
        if self.retain_bytes {
            self.buffer.extend_from_slice(chunk);
        }
        self.bytes_written = next_total;
        Ok(())
    }

    fn finalize_digest(self) -> Result<([u8; 32], u64, Vec<u8>), EdgeError> {
        if !self.finished {
            return Err(EdgeError::AttachmentUploadFailed(
                "attachment stream did not finish cleanly",
            ));
        }
        let finished = self.hasher.finish();
        let sha: [u8; 32] = finished
            .as_ref()
            .try_into()
            .map_err(|_| EdgeError::Internal("SHA-256 digest length mismatch"))?;
        Ok((sha, self.bytes_written, self.buffer))
    }
}

impl AttachmentSink for ManagedAttachmentSink {
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>> {
        let result = self.push_chunk(chunk);
        Box::pin(async move { result })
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
    let (dl, sha, payload) =
        download_attachment_payload(d, target, (cap, use_egress, retain)).await?;
    if let ManagedAttachmentTarget::PresignedUpload {
        upload_url,
        headers,
        bucket,
        key,
    } = dest
    {
        let loc = (bucket.as_deref(), key.as_deref());
        let client = &d.service.internal_upload_client;
        upload_to_managed_target(client, upload_url, headers, loc, (&sha, payload)).await?;
        return Ok((dl, Vec::new()));
    }
    Ok((dl, payload))
}

async fn download_attachment_payload(
    d: &DispatchCtx<'_>,
    (scope, att): (&ExternalScope, &ExternalAttachmentRef),
    (cap, use_egress, retain): (u64, bool, bool),
) -> Result<(DownloadedAttachment, [u8; 32], Vec<u8>), EdgeError> {
    let mut sink = ManagedAttachmentSink::new(att.filename.clone(), cap, retain);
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
    let (sha, bytes_written, payload) = sink.finalize_digest()?;
    let sha_hex = Digest::from_slice(&sha)
        .map_err(|_| EdgeError::Internal("invalid SHA-256"))?
        .to_string();
    (dl.bytes_written, dl.sha256_hex) = (bytes_written, Some(sha_hex));
    Ok((dl, sha, payload))
}

async fn download_via_egress(
    d: &DispatchCtx<'_>,
    scope: &ExternalScope,
    att: &ExternalAttachmentRef,
    cap: u64,
    sink: &mut ManagedAttachmentSink,
) -> Result<DownloadedAttachment, EdgeError> {
    let mut req = EgressRequest::get(att.download_url.clone(), d.req_ctx.correlation_id.clone());
    req.max_response_bytes = cap;
    req.configured_host = Some(d.req_ctx.host.clone());
    req.scope_key = Some(scope.canonical_id.clone());
    if att.requires_provider_auth {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", d.cred.secret()))
            .map_err(|_| EdgeError::BadRequest("invalid provider credential header"))?;
        auth.set_sensitive(true);
        req.headers.insert(AUTHORIZATION, auth);
    }
    let svc = d.service;
    svc.egress
        .stream_attachment(d.manifest, req, &att.filename, sink, &svc.rate_limiter)
        .await
        .map_err(EdgeError::from)
}

async fn upload_to_managed_target(
    client: &Client,
    upload_url: &str,
    extra_headers: &BTreeMap<String, String>,
    locator_parts: (Option<&str>, Option<&str>),
    verified_payload: (&[u8; 32], Vec<u8>),
) -> Result<(), EdgeError> {
    let (sha_bytes, payload) = verified_payload;
    let url = parse_internal_url(upload_url, true)
        .map_err(|()| EdgeError::BadRequest("managed upload URL must use https"))?;
    match locator_parts {
        (Some(bucket), Some(key)) => validate_staging_locator(bucket, key, url.path())?,
        (None, None) => {}
        _ => {
            return Err(EdgeError::BadRequest(
                "managed upload locator requires both bucket and key",
            ));
        }
    }
    let checksum_b64 = checksum(sha_bytes);
    let headers = build_managed_upload_headers(extra_headers, payload.len() as u64, &checksum_b64)?;
    let resp = client
        .put(url)
        .headers(headers)
        .body(payload)
        .send()
        .await
        .map_err(|_| EdgeError::AttachmentUploadFailed("managed object upload transport failed"))?;
    if !resp.status().is_success() {
        return Err(EdgeError::AttachmentUploadFailed(
            "managed object upload was refused",
        ));
    }
    Ok(())
}

fn validate_staging_locator(bucket: &str, key: &str, url_path: &str) -> Result<(), EdgeError> {
    let loc = Locator::new(bucket, key).map_err(|_| EdgeError::BadRequest("bad locator"))?;
    if loc.staging_upload().is_none() || !loc.route_matches(url_path) {
        return Err(EdgeError::BadRequest("upload URL mismatches locator"));
    }
    Ok(())
}

fn build_managed_upload_headers(
    extra_headers: &BTreeMap<String, String>,
    byte_len: u64,
    checksum_b64: &str,
) -> Result<HeaderMap, EdgeError> {
    let mut headers = HeaderMap::new();
    for (k, v) in extra_headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| EdgeError::BadRequest("invalid managed upload header name"))?;
        let mut value = HeaderValue::from_str(v)
            .map_err(|_| EdgeError::BadRequest("invalid managed upload header value"))?;
        if name.as_str().eq_ignore_ascii_case(CHECKSUM_HEADER) && v != checksum_b64 {
            return Err(EdgeError::AttachmentUploadFailed("digest mismatch"));
        }
        if name.as_str().eq_ignore_ascii_case(GRANT_HEADER) {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    let len_val = HeaderValue::from_str(&byte_len.to_string())
        .map_err(|_| EdgeError::Internal("invalid content length"))?;
    let sum_val =
        HeaderValue::from_str(checksum_b64).map_err(|_| EdgeError::Internal("invalid checksum"))?;
    headers.insert(CONTENT_LENGTH, len_val);
    headers.insert(HeaderName::from_static(CHECKSUM_HEADER), sum_val);
    Ok(headers)
}
