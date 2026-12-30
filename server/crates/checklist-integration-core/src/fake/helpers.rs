//! Credential, attachment, record lookup and write-back helpers for `FakeIssueSource`.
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
use crate::text::{MarkerStyle, append_idempotency_marker, has_idempotency_marker};
use time::OffsetDateTime;

const STREAM_CHUNK_BYTES: usize = 4096;

pub(super) fn check_credential(
    config: &FakeSourceConfig,
    credential: &ResolvedCredential,
) -> Result<ValidatedAccount, SourceError> {
    use FakeCredentialBehavior as C;
    match config.credentials.get(credential.secret()) {
        Some(C::Valid { account }) => {
            let mut resolved = account.clone();
            if resolved.account_display.is_empty()
                && let Some(hint) = &credential.account_hint
            {
                resolved.account_display = hint.clone();
            }
            Ok(resolved)
        }
        Some(C::Rejected { message }) => Err(SourceError::CredentialRejected {
            message: message.clone(),
        }),
        Some(C::Expired {
            expired_at,
            message,
        }) => Err(SourceError::CredentialExpired {
            expired_at: *expired_at,
            message: message.clone(),
        }),
        Some(C::PermissionMissing {
            missing_permissions,
            message,
        }) => Err(SourceError::PermissionMissing {
            missing_permissions: missing_permissions.clone(),
            message: message.clone(),
        }),
        Some(C::ApprovalPending { message }) => Err(SourceError::ApprovalPending {
            message: message.clone(),
        }),
        Some(C::InstallationMissing {
            install_url,
            message,
        }) => Err(SourceError::InstallationMissing {
            install_url: install_url.clone(),
            message: message.clone(),
        }),
        Some(C::VaultUnavailable { message }) => Err(SourceError::VaultUnavailable {
            message: message.clone(),
        }),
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

fn scope_not_found(scope: &ExternalScope) -> SourceError {
    SourceError::ScopeNotFound {
        scope: scope.canonical_id.clone(),
        message: format!("scope {} not found", scope.canonical_id),
    }
}

pub(super) fn scope_records<'a>(
    config: &'a FakeSourceConfig,
    scope: &ExternalScope,
) -> Result<&'a [FakeItemRecord], SourceError> {
    config
        .items
        .get(&scope.canonical_id)
        .map(Vec::as_slice)
        .ok_or_else(|| scope_not_found(scope))
}

fn locate_record_index(
    records: &[FakeItemRecord],
    external_id: &str,
) -> Result<usize, SourceError> {
    records
        .iter()
        .position(|rec| rec.item.external_id == external_id && !rec.deleted_or_transferred)
        .ok_or_else(|| SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: format!("item {external_id} not found or deleted/transferred"),
        })
}

pub(super) fn find_record<'a>(
    config: &'a FakeSourceConfig,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<&'a FakeItemRecord, SourceError> {
    let records = scope_records(config, scope)?;
    Ok(&records[locate_record_index(records, external_id)?])
}

pub(super) fn find_record_mut<'a>(
    config: &'a mut FakeSourceConfig,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<&'a mut FakeItemRecord, SourceError> {
    let records = config
        .items
        .get_mut(&scope.canonical_id)
        .ok_or_else(|| scope_not_found(scope))?;
    let idx = locate_record_index(records, external_id)?;
    Ok(&mut records[idx])
}

pub(super) fn resolve_attachment_bytes(
    manifest: &IntegrationProviderManifest,
    config: &FakeSourceConfig,
    ctx: &EdgeRequestContext,
    request: AttachmentDownloadRequest<'_>,
) -> Result<Vec<u8>, SourceError> {
    let att = request.attachment;
    let filename = || att.filename.clone();
    if !manifest.url_allowed(&att.download_url, Some(&ctx.host)) {
        let host = crate::ProviderHttp::extract_http_host(&att.download_url)
            .unwrap_or_else(|| att.download_url.clone());
        return Err(SourceError::AttachmentHostDisallowed {
            filename: filename(),
            host,
        });
    }
    if let Some(declared) = att.declared_bytes.filter(|&d| d > request.max_bytes) {
        return Err(SourceError::AttachmentTooLarge {
            filename: filename(),
            max_bytes: request.max_bytes,
            observed_bytes: Some(declared),
        });
    }
    match config.attachments.get(&att.download_url) {
        Some(FakeAttachmentBehavior::Bytes { data }) => Ok(data.clone()),
        Some(FakeAttachmentBehavior::AccessDenied { message }) => {
            Err(SourceError::AttachmentAccessDenied {
                filename: filename(),
                message: message.clone(),
            })
        }
        Some(FakeAttachmentBehavior::HostDisallowed { host }) => {
            Err(SourceError::AttachmentHostDisallowed {
                filename: filename(),
                host: host.clone(),
            })
        }
        None => Err(SourceError::AttachmentAccessDenied {
            filename: filename(),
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
    let bytes_written = payload.len() as u64;
    if bytes_written > max_bytes {
        return Err(SourceError::AttachmentTooLarge {
            filename: attachment.filename.clone(),
            max_bytes,
            observed_bytes: Some(bytes_written),
        });
    }
    for chunk in payload.chunks(STREAM_CHUNK_BYTES) {
        sink.write_chunk(chunk).await?;
    }
    sink.finish().await?;
    Ok(DownloadedAttachment {
        filename: attachment.filename.clone(),
        media_type: attachment.media_type.clone(),
        bytes_written,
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
    let existing = record.item.comments.iter().any(|c| {
        c.checklist_marker.as_deref() == Some(action.idempotency_marker.as_str())
            || has_idempotency_marker(&c.body_markdown, &action.idempotency_marker)
    });
    update_item_state(manifest, &mut record.item, action.kind);
    let (applied_via, text, external_action_id) = if existing {
        (
            Some(ActionAppliedVia::AlreadyAppliedMarker),
            "Action marker already present; skipped duplicate comment.".to_owned(),
            None,
        )
    } else {
        let comment_id = format!("fake-action-{seq}");
        record.item.comments.push(ExternalComment {
            external_comment_id: comment_id.clone(),
            author: ExternalActor {
                handle: "checklist-bot".to_owned(),
                display_name: Some("Checklist".to_owned()),
                is_bot: true,
            },
            body_markdown: append_idempotency_marker(
                &action.comment_body,
                &action.idempotency_marker,
                style,
            ),
            created_at: at,
            updated_at: Some(at),
            checklist_marker: Some(action.idempotency_marker.clone()),
        });
        record.item.updated_at = at;
        (
            Some(ActionAppliedVia::Executed),
            format!("Applied {:?} on {}", action.kind, record.item.external_key),
            Some(comment_id),
        )
    };
    ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via,
        text,
        at,
        external_action_id,
        reason_code: None,
    }
}

fn update_item_state(
    manifest: &IntegrationProviderManifest,
    item: &mut ExternalItem,
    kind: ExternalActionKind,
) {
    let (next, reason) = match kind {
        ExternalActionKind::Comment => return,
        ExternalActionKind::CloseCompleted => (NormalizedExternalState::Closed, Some("completed")),
        ExternalActionKind::CloseNotPlanned => {
            (NormalizedExternalState::Closed, Some("not_planned"))
        }
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve => {
            (NormalizedExternalState::Open, None)
        }
        ExternalActionKind::Resolve => (NormalizedExternalState::Resolved, Some("resolved")),
    };
    item.state_reason = reason.map(str::to_owned);
    item.normalized_state = next;
    item.state_label = manifest.state_label(next).to_owned();
}
