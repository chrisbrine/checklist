//! Credential, attachment, record lookup and write-back helpers for `FakeIssueSource`.

use time::OffsetDateTime;

use crate::error::SourceError;
use crate::fake::{
    FakeAttachmentBehavior, FakeCredentialBehavior, FakeItemRecord, FakeSourceConfig,
};
use crate::manifest::IntegrationProviderManifest;
use crate::model::{
    ActionAppliedVia, ActionReceiptState, DownloadedAttachment, ExternalAction, ExternalActionKind,
    ExternalActionReceipt, ExternalActor, ExternalAttachmentRef, ExternalComment, ExternalItem,
    ExternalScope, NormalizedExternalState,
};
use crate::source::{
    AttachmentDownloadRequest, AttachmentSink, EdgeRequestContext, ResolvedCredential,
    ValidatedAccount,
};
use crate::text::{MarkerStyle, append_idempotency_marker, parse_idempotency_marker};

const STREAM_CHUNK_BYTES: usize = 4096;

pub(super) fn check_credential(
    config: &FakeSourceConfig,
    credential: &ResolvedCredential,
) -> Result<ValidatedAccount, SourceError> {
    match config.credentials.get(credential.secret()) {
        Some(FakeCredentialBehavior::Valid { account }) => {
            let mut resolved = account.clone();
            if resolved.account_display.is_empty()
                && let Some(hint) = &credential.account_hint
            {
                resolved.account_display = hint.clone();
            }
            Ok(resolved)
        }
        Some(FakeCredentialBehavior::Rejected { message }) => {
            Err(SourceError::CredentialRejected {
                message: message.clone(),
            })
        }
        Some(FakeCredentialBehavior::Expired {
            expired_at,
            message,
        }) => Err(SourceError::CredentialExpired {
            expired_at: *expired_at,
            message: message.clone(),
        }),
        Some(FakeCredentialBehavior::PermissionMissing {
            missing_permissions,
            message,
        }) => Err(SourceError::PermissionMissing {
            missing_permissions: missing_permissions.clone(),
            message: message.clone(),
        }),
        Some(FakeCredentialBehavior::ApprovalPending { message }) => {
            Err(SourceError::ApprovalPending {
                message: message.clone(),
            })
        }
        Some(FakeCredentialBehavior::InstallationMissing {
            install_url,
            message,
        }) => Err(SourceError::InstallationMissing {
            install_url: install_url.clone(),
            message: message.clone(),
        }),
        Some(FakeCredentialBehavior::VaultUnavailable { message }) => {
            Err(SourceError::VaultUnavailable {
                message: message.clone(),
            })
        }
        None => Err(SourceError::CredentialRejected {
            message: "unknown credential".to_owned(),
        }),
    }
}

pub(super) fn check_rate_limit(
    config: &FakeSourceConfig,
    scope: &ExternalScope,
) -> Result<(), SourceError> {
    let Some(raw) = config.rate_limited_scopes.get(&scope.canonical_id) else {
        return Ok(());
    };
    let retry_after_at =
        OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok();
    Err(SourceError::RateLimited {
        retry_after_at,
        message: format!("rate limited on scope {}", scope.canonical_id),
    })
}

pub(super) fn scope_records<'a>(
    config: &'a FakeSourceConfig,
    scope: &ExternalScope,
) -> Result<&'a [FakeItemRecord], SourceError> {
    config
        .items
        .get(&scope.canonical_id)
        .map(Vec::as_slice)
        .ok_or_else(|| SourceError::ScopeNotFound {
            scope: scope.canonical_id.clone(),
            message: format!("scope {} not found", scope.canonical_id),
        })
}

fn locate_record_index(
    records: &[FakeItemRecord],
    external_id: &str,
) -> Result<usize, SourceError> {
    let index = records
        .iter()
        .position(|rec| rec.item.external_id == external_id)
        .ok_or_else(|| SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: format!("item {external_id} not found"),
        })?;
    if records[index].deleted_or_transferred {
        return Err(SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: format!("item {external_id} was deleted or transferred"),
        });
    }
    Ok(index)
}

pub(super) fn find_record<'a>(
    config: &'a FakeSourceConfig,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<&'a FakeItemRecord, SourceError> {
    let records = scope_records(config, scope)?;
    let index = locate_record_index(records, external_id)?;
    Ok(&records[index])
}

pub(super) fn find_record_mut<'a>(
    config: &'a mut FakeSourceConfig,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<&'a mut FakeItemRecord, SourceError> {
    let records =
        config
            .items
            .get_mut(&scope.canonical_id)
            .ok_or_else(|| SourceError::ScopeNotFound {
                scope: scope.canonical_id.clone(),
                message: format!("scope {} not found", scope.canonical_id),
            })?;
    let index = locate_record_index(records, external_id)?;
    Ok(&mut records[index])
}

pub(super) fn resolve_attachment_bytes(
    manifest: &IntegrationProviderManifest,
    config: &FakeSourceConfig,
    ctx: &EdgeRequestContext,
    request: AttachmentDownloadRequest<'_>,
) -> Result<Vec<u8>, SourceError> {
    let attachment = request.attachment;
    if !manifest.url_allowed(&attachment.download_url, Some(&ctx.host)) {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: attachment.filename.clone(),
            host: extract_url_host(&attachment.download_url).to_owned(),
        });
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
    match config.attachments.get(&attachment.download_url) {
        Some(FakeAttachmentBehavior::Bytes { data }) => Ok(data.clone()),
        Some(FakeAttachmentBehavior::AccessDenied { message }) => {
            Err(SourceError::AttachmentAccessDenied {
                filename: attachment.filename.clone(),
                message: message.clone(),
            })
        }
        Some(FakeAttachmentBehavior::HostDisallowed { host }) => {
            Err(SourceError::AttachmentHostDisallowed {
                filename: attachment.filename.clone(),
                host: host.clone(),
            })
        }
        None => Err(SourceError::AttachmentAccessDenied {
            filename: attachment.filename.clone(),
            message: "attachment not found".to_owned(),
        }),
    }
}

pub(super) async fn stream_to_sink(
    payload: &[u8],
    attachment: &ExternalAttachmentRef,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    if payload.len() as u64 > max_bytes {
        return Err(SourceError::AttachmentTooLarge {
            filename: attachment.filename.clone(),
            max_bytes,
            observed_bytes: Some(payload.len() as u64),
        });
    }
    for chunk in payload.chunks(STREAM_CHUNK_BYTES) {
        sink.write_chunk(chunk).await?;
    }
    sink.finish().await?;
    Ok(DownloadedAttachment {
        filename: attachment.filename.clone(),
        media_type: attachment.media_type.clone(),
        bytes_written: payload.len() as u64,
        sha256_hex: None,
    })
}

pub(super) fn apply_record_action(
    manifest: &IntegrationProviderManifest,
    record: &mut FakeItemRecord,
    action: &ExternalAction,
    style: MarkerStyle,
    at: OffsetDateTime,
    seq: u64,
) -> ExternalActionReceipt {
    let existing = record.item.comments.iter().any(|comment| {
        comment.checklist_marker.as_deref() == Some(action.idempotency_marker.as_str())
            || parse_idempotency_marker(&comment.body_markdown).as_deref()
                == Some(action.idempotency_marker.as_str())
    });
    update_item_state(manifest, &mut record.item, action.kind);
    if existing {
        return ExternalActionReceipt {
            state: ActionReceiptState::Applied,
            applied_via: Some(ActionAppliedVia::AlreadyAppliedMarker),
            text: "Action marker already present; skipped duplicate comment.".to_owned(),
            at,
            external_action_id: None,
            reason_code: None,
        };
    }
    let body = append_idempotency_marker(&action.comment_body, &action.idempotency_marker, style);
    let comment_id = format!("fake-action-{seq}");
    record.item.comments.push(ExternalComment {
        external_comment_id: comment_id.clone(),
        author: ExternalActor {
            handle: "checklist-bot".to_owned(),
            display_name: Some("Checklist".to_owned()),
            is_bot: true,
        },
        body_markdown: body,
        created_at: at,
        updated_at: Some(at),
        checklist_marker: Some(action.idempotency_marker.clone()),
    });
    record.item.updated_at = at;
    ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via: Some(ActionAppliedVia::Executed),
        text: format!("Applied {:?} on {}", action.kind, record.item.external_key),
        at,
        external_action_id: Some(comment_id),
        reason_code: None,
    }
}

fn update_item_state(
    manifest: &IntegrationProviderManifest,
    item: &mut ExternalItem,
    kind: ExternalActionKind,
) {
    let next = match kind {
        ExternalActionKind::Comment => return,
        ExternalActionKind::CloseCompleted => {
            item.state_reason = Some("completed".to_owned());
            NormalizedExternalState::Closed
        }
        ExternalActionKind::CloseNotPlanned => {
            item.state_reason = Some("not_planned".to_owned());
            NormalizedExternalState::Closed
        }
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve => {
            item.state_reason = None;
            NormalizedExternalState::Open
        }
        ExternalActionKind::Resolve => {
            item.state_reason = Some("resolved".to_owned());
            NormalizedExternalState::Resolved
        }
    };
    item.normalized_state = next;
    item.state_label = manifest.state_label(next).to_owned();
}

fn extract_url_host(url: &str) -> &str {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split(['/', '?', '#', ':']).next().unwrap_or(url)
}
