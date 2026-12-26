//! Bounded streaming attachment sink and managed-object upload path (`checklist-object-operations`).

use std::collections::BTreeMap;

use checklist_domain::identity::Digest;
use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, AttachmentDownloadRequest, AttachmentSink, DownloadedAttachment,
    EdgeRequestContext, ExternalAttachmentRef, ExternalScope, IntegrationProviderManifest,
    IssueSource, ResolvedCredential, SourceError, SourceFuture,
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
use crate::server::EdgeService;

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

pub(crate) struct AttachmentExecInput<'a> {
    pub(crate) service: &'a EdgeService,
    pub(crate) source: &'a dyn IssueSource,
    pub(crate) manifest: &'a IntegrationProviderManifest,
    pub(crate) ctx: &'a EdgeRequestContext,
    pub(crate) credential: &'a ResolvedCredential,
    pub(crate) scope: &'a ExternalScope,
    pub(crate) attachment: &'a ExternalAttachmentRef,
    pub(crate) max_bytes: u64,
    pub(crate) destination: &'a ManagedAttachmentTarget,
    pub(crate) use_egress_stream: bool,
}

pub(crate) async fn execute_attachment_download(
    input: AttachmentExecInput<'_>,
) -> Result<DownloadedAttachment, EdgeError> {
    let cap = input.max_bytes.min(ATTACHMENT_MAX_BYTES);
    let retain_bytes = matches!(
        input.destination,
        ManagedAttachmentTarget::PresignedUpload { .. }
    );
    let mut sink = ManagedAttachmentSink::new(input.attachment.filename.clone(), cap, retain_bytes);
    let mut downloaded = if input.use_egress_stream {
        download_via_egress(&input, cap, &mut sink).await?
    } else {
        let req = AttachmentDownloadRequest {
            scope: input.scope,
            attachment: input.attachment,
            max_bytes: cap,
        };
        input
            .source
            .download_attachment(input.ctx, input.credential, req, &mut sink)
            .await?
    };
    let (sha_bytes, bytes_written, payload) = sink.finalize_digest()?;
    let sha_hex = Digest::from_slice(&sha_bytes)
        .map_err(|_| EdgeError::Internal("invalid SHA-256"))?
        .to_string();
    if let ManagedAttachmentTarget::PresignedUpload {
        upload_url,
        headers,
        bucket,
        key,
    } = input.destination
    {
        upload_to_managed_target(
            &input.service.internal_upload_client,
            upload_url,
            headers,
            (bucket.as_deref(), key.as_deref()),
            (&sha_bytes, payload),
        )
        .await?;
    }
    downloaded.bytes_written = bytes_written;
    downloaded.sha256_hex = Some(sha_hex);
    Ok(downloaded)
}

async fn download_via_egress(
    input: &AttachmentExecInput<'_>,
    cap: u64,
    sink: &mut ManagedAttachmentSink,
) -> Result<DownloadedAttachment, EdgeError> {
    let mut req = EgressRequest::get(
        input.attachment.download_url.clone(),
        input.ctx.correlation_id.clone(),
    );
    req.max_response_bytes = cap;
    req.configured_host = Some(input.ctx.host.clone());
    req.scope_key = Some(input.scope.canonical_id.clone());
    if input.attachment.requires_provider_auth {
        let mut auth_val = HeaderValue::from_str(&format!("Bearer {}", input.credential.secret()))
            .map_err(|_| EdgeError::BadRequest("invalid provider credential header"))?;
        auth_val.set_sensitive(true);
        req.headers.insert(AUTHORIZATION, auth_val);
    }
    input
        .service
        .egress
        .stream_attachment(
            input.manifest,
            req,
            &input.attachment.filename,
            sink,
            &input.service.rate_limiter,
        )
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
    if let (Some(bucket), Some(key)) = locator_parts {
        let locator = Locator::new(bucket, key)
            .map_err(|_| EdgeError::BadRequest("invalid managed object locator"))?;
        if locator.staging_upload().is_none() || !locator.route_matches(url.path()) {
            return Err(EdgeError::BadRequest(
                "managed upload URL does not match staging locator",
            ));
        }
    }
    let checksum_b64 = checksum(sha_bytes);
    let headers = build_managed_upload_headers(extra_headers, payload.len() as u64, &checksum_b64)?;
    let response = client
        .put(url)
        .headers(headers)
        .body(payload)
        .send()
        .await
        .map_err(|_| EdgeError::AttachmentUploadFailed("managed object upload transport failed"))?;
    if !response.status().is_success() {
        return Err(EdgeError::AttachmentUploadFailed(
            "managed object upload was refused",
        ));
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
            return Err(EdgeError::AttachmentUploadFailed(
                "downloaded attachment digest mismatched expected upload checksum",
            ));
        }
        if name.as_str().eq_ignore_ascii_case(GRANT_HEADER) {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    let len_value = HeaderValue::from_str(&byte_len.to_string())
        .map_err(|_| EdgeError::Internal("invalid content length header"))?;
    headers.insert(CONTENT_LENGTH, len_value);
    let checksum_val = HeaderValue::from_str(checksum_b64)
        .map_err(|_| EdgeError::Internal("invalid checksum header"))?;
    headers.insert(HeaderName::from_static(CHECKSUM_HEADER), checksum_val);
    Ok(headers)
}
