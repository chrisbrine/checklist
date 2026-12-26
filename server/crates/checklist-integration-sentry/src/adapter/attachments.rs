//! Event attachment listing (with 403 skip recording) and bounded streaming download (§4.3, §8.2).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, DownloadedAttachment, EdgeRequestContext,
    ExternalAttachmentRef, IntegrationReasonCode, ResolvedCredential, SourceError,
};

use crate::adapter::SentryIssueSource;
use crate::adapter::assemble::map_attachment_ref;
use crate::adapter::fetch::IssueTarget;
use crate::api::issue::SentryAttachment;
use crate::http::errors::ErrorContext;
use crate::http::headers::extract_url_host;

enum EventAttachmentFetch {
    Found {
        raw: Value,
        attachments: Vec<SentryAttachment>,
    },
    AccessDenied {
        path: String,
        message: String,
    },
    Empty,
}

pub(super) async fn fetch_event_attachments(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &IssueTarget<'_>,
    event_ids: &[String],
    raw_payloads: &mut BTreeMap<String, Value>,
) -> Result<Vec<ExternalAttachmentRef>, SourceError> {
    let mut refs = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut raw_list = Vec::new();
    let mut skipped_events = Vec::new();
    for event_id in event_ids {
        match fetch_one_event_attachments(source, ctx, credential, target, event_id).await? {
            EventAttachmentFetch::Found { raw, attachments } => {
                raw_list.push(json!({ "event_id": event_id, "attachments": raw }));
                append_unique_attachments(target, event_id, attachments, &mut seen_ids, &mut refs);
            }
            EventAttachmentFetch::AccessDenied { path, message } => {
                skipped_events.push(json!({
                    "event_id": event_id,
                    "reason_code": IntegrationReasonCode::AttachmentAccessDenied.as_str(),
                    "message": message,
                }));
                refs.push(denied_attachment_ref(target.region_host, event_id, &path));
            }
            EventAttachmentFetch::Empty => {}
        }
    }
    if !raw_list.is_empty() {
        raw_payloads.insert("attachments".to_owned(), Value::Array(raw_list));
    }
    if !skipped_events.is_empty() {
        raw_payloads.insert(
            "attachments_skipped".to_owned(),
            Value::Array(skipped_events),
        );
    }
    Ok(refs)
}

async fn fetch_one_event_attachments(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &IssueTarget<'_>,
    event_id: &str,
) -> Result<EventAttachmentFetch, SourceError> {
    let path = format!(
        "/api/0/projects/{}/{}/events/{event_id}/attachments/",
        target.org, target.project
    );
    match source
        .http
        .get_json::<Vec<SentryAttachment>>(
            ctx,
            credential,
            target.region_host,
            &path,
            ErrorContext::Item {
                external_id: event_id,
            },
        )
        .await
    {
        Ok(resp) => Ok(EventAttachmentFetch::Found {
            raw: resp.raw,
            attachments: resp.value,
        }),
        Err(SourceError::PermissionMissing { message, .. }) => {
            Ok(EventAttachmentFetch::AccessDenied { path, message })
        }
        Err(SourceError::ItemDeletedOrTransferred { .. }) => Ok(EventAttachmentFetch::Empty),
        Err(err) => Err(err),
    }
}

fn append_unique_attachments(
    target: &IssueTarget<'_>,
    event_id: &str,
    attachments: Vec<SentryAttachment>,
    seen_ids: &mut BTreeSet<String>,
    refs: &mut Vec<ExternalAttachmentRef>,
) {
    for att in attachments {
        if seen_ids.insert(att.id.clone()) {
            refs.push(map_attachment_ref(target, event_id, att));
        }
    }
}

fn denied_attachment_ref(region_host: &str, event_id: &str, path: &str) -> ExternalAttachmentRef {
    ExternalAttachmentRef {
        external_attachment_id: None,
        filename: format!("event-{event_id}-attachments"),
        media_type: None,
        declared_bytes: None,
        download_url: format!("https://{region_host}{path}"),
        requires_provider_auth: true,
        skip_reason: Some(IntegrationReasonCode::AttachmentAccessDenied),
    }
}

pub(super) async fn download_attachment(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    request: AttachmentDownloadRequest<'_>,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let attachment = request.attachment;
    if let Some(reason) = attachment.skip_reason {
        return Err(skip_reason_to_error(
            reason,
            attachment.filename.clone(),
            &attachment.download_url,
            request.max_bytes,
            attachment.declared_bytes,
        ));
    }
    if let Some(declared) = attachment.declared_bytes
        && declared > request.max_bytes
    {
        return Err(SourceError::AttachmentTooLarge {
            filename: attachment.filename.clone(),
            max_bytes: request.max_bytes,
            observed_bytes: Some(declared),
        });
    }
    source
        .http
        .stream_attachment(ctx, credential, attachment, request.max_bytes, sink)
        .await
}

fn skip_reason_to_error(
    reason: IntegrationReasonCode,
    filename: String,
    download_url: &str,
    max_bytes: u64,
    declared_bytes: Option<u64>,
) -> SourceError {
    match reason {
        IntegrationReasonCode::AttachmentAccessDenied => SourceError::AttachmentAccessDenied {
            filename,
            message: "Sentry refused attachment access (attachment access role required)"
                .to_owned(),
        },
        IntegrationReasonCode::AttachmentTooLarge => SourceError::AttachmentTooLarge {
            filename,
            max_bytes,
            observed_bytes: declared_bytes,
        },
        IntegrationReasonCode::AttachmentHostDisallowed => SourceError::AttachmentHostDisallowed {
            filename,
            host: extract_url_host(download_url)
                .unwrap_or("unknown")
                .to_ascii_lowercase(),
        },
        _ => SourceError::ProviderUnreachable {
            status: None,
            message: format!("attachment {filename} skipped: {reason}"),
        },
    }
}
