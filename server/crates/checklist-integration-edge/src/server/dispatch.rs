//! Credential resolution and leased `IssueSource` dispatch inside `checklist-integration-edge`.

use checklist_integration_core::{
    ChangedItemsRequest, CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext,
    IntegrationProviderManifest, IssueSource, ProviderCapability, ResolvedCredential, SourceError,
};
use time::OffsetDateTime;

use crate::credentials::CredentialAad;
use crate::error::EdgeError;
use crate::logging::EdgeOperationLabel;
use crate::protocol::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeExecuteResponse, EdgeOperation,
    EdgeOperationResult, decode_ciphertext_b64,
};
use crate::server::EdgeService;
use crate::server::attachment::{AttachmentExecInput, execute_attachment_download};

/// Map an `EdgeOperation` to its fixed §8.4 audit log operation label.
pub(crate) const fn operation_label(op: &EdgeOperation) -> EdgeOperationLabel {
    match op {
        EdgeOperation::ValidateCredential => EdgeOperationLabel::ValidateCredential,
        EdgeOperation::ListScopes { .. } => EdgeOperationLabel::ListScopes,
        EdgeOperation::ListChangedItems { .. } => EdgeOperationLabel::ListChangedItems,
        EdgeOperation::FetchItemFull { .. } => EdgeOperationLabel::FetchItemFull,
        EdgeOperation::DownloadAttachment { .. } => EdgeOperationLabel::DownloadAttachment,
        EdgeOperation::ApplyAction { .. } => EdgeOperationLabel::ApplyAction,
    }
}

/// Resolve credentials inside the edge, acquire rate-limit slot, and dispatch to the provider.
pub(crate) async fn execute_operation(
    service: &EdgeService,
    req: EdgeExecuteRequest,
) -> Result<EdgeExecuteResponse, EdgeError> {
    let source = service.registry.operational_source(&req.provider_id)?;
    let manifest = service.registry.require_enabled(&req.provider_id)?;
    let cred = resolve_credential(
        service,
        &req.provider_id,
        &req.correlation_id,
        &req.credential,
    )
    .await?;
    if !manifest.host_allowed(&cred.host, Some(&cred.host)) {
        return Err(EdgeError::BadRequest(
            "credential host is not allowlisted for provider",
        ));
    }
    let scope_key = derive_scope_key(&req.operation, req.scope_key.as_deref());
    let _permit = service
        .rate_limiter
        .acquire(&req.provider_id, scope_key.as_deref())
        .await?;
    let ctx = EdgeRequestContext {
        correlation_id: req.correlation_id.clone(),
        host: cred.host.clone(),
        observed_at: OffsetDateTime::now_utc(),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    };
    let result = dispatch_source_op(
        service,
        source.as_ref(),
        manifest,
        &ctx,
        &cred,
        req.operation,
    )
    .await;
    if let Err(EdgeError::Source(SourceError::RateLimited {
        retry_after_at: Some(until),
        ..
    })) = &result
    {
        service
            .rate_limiter
            .record_backoff(&req.provider_id, scope_key.as_deref(), *until);
    }
    Ok(EdgeExecuteResponse {
        correlation_id: req.correlation_id,
        provider_id: req.provider_id,
        result: result?,
    })
}

async fn resolve_credential(
    service: &EdgeService,
    provider_id: &str,
    correlation_id: &str,
    input: &EdgeCredentialInput,
) -> Result<ResolvedCredential, EdgeError> {
    match input {
        EdgeCredentialInput::Ciphertext {
            connection_id,
            credential_kind,
            ciphertext_b64,
            host,
            account_hint,
            expires_at,
            ..
        } => {
            let ct = decode_ciphertext_b64(ciphertext_b64)?;
            let aad = CredentialAad {
                server_id: service.server_id,
                store_incarnation: service.store_incarnation,
                connection_id,
                provider_id,
            };
            let secret = service.key_ring.decrypt(&aad, &ct)?;
            let mut cred = ResolvedCredential::new(*credential_kind, secret.expose(), host);
            cred.account_hint = account_hint.clone();
            cred.expires_at = *expires_at;
            Ok(cred)
        }
        EdgeCredentialInput::VaultReference {
            vault_secret_name,
            host,
            account_hint,
        } => {
            let vault = service.vault.as_ref().ok_or_else(|| {
                EdgeError::Source(SourceError::VaultUnavailable {
                    message: "vault secret resolver is not configured".to_owned(),
                })
            })?;
            let secret = vault
                .resolve_secret(vault_secret_name, correlation_id)
                .await?;
            let mut cred =
                ResolvedCredential::new(CredentialKind::VaultReference, secret.expose(), host);
            cred.account_hint = account_hint.clone();
            Ok(cred)
        }
    }
}

async fn dispatch_source_op(
    service: &EdgeService,
    source: &dyn IssueSource,
    manifest: &IntegrationProviderManifest,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    operation: EdgeOperation,
) -> Result<EdgeOperationResult, EdgeError> {
    match operation {
        EdgeOperation::ValidateCredential => Ok(EdgeOperationResult::ValidateCredential(
            source.validate_credential(ctx, cred).await?,
        )),
        EdgeOperation::ListScopes {
            query,
            cursor,
            limit,
        } => Ok(EdgeOperationResult::ListScopes(
            source
                .list_scopes(ctx, cred, query.as_deref(), cursor.as_deref(), limit)
                .await?,
        )),
        EdgeOperation::ListChangedItems {
            scope,
            cursor,
            filters,
            limit,
        } => {
            service
                .registry
                .require_capability(&manifest.id, ProviderCapability::Intake)?;
            let req = ChangedItemsRequest {
                scope: &scope,
                cursor: &cursor,
                filters: &filters,
                limit,
            };
            Ok(EdgeOperationResult::ListChangedItems(
                source.list_changed_items(ctx, cred, req).await?,
            ))
        }
        other => dispatch_item_or_action(service, source, manifest, ctx, cred, other).await,
    }
}

async fn dispatch_item_or_action(
    service: &EdgeService,
    source: &dyn IssueSource,
    manifest: &IntegrationProviderManifest,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    operation: EdgeOperation,
) -> Result<EdgeOperationResult, EdgeError> {
    match operation {
        EdgeOperation::FetchItemFull { scope, external_id } => {
            service
                .registry
                .require_capability(&manifest.id, ProviderCapability::FullFetch)?;
            let item = source
                .fetch_item_full(ctx, cred, &scope, &external_id)
                .await?;
            Ok(EdgeOperationResult::FetchItemFull(Box::new(item)))
        }
        op @ EdgeOperation::DownloadAttachment { .. } => {
            dispatch_attachment_op(service, source, manifest, ctx, cred, op).await
        }
        EdgeOperation::ApplyAction {
            scope,
            external_id,
            action,
        } => {
            service
                .registry
                .require_action_supported(&manifest.id, action.kind)?;
            let receipt = source
                .apply_action(ctx, cred, &scope, &external_id, &action)
                .await?;
            Ok(EdgeOperationResult::ApplyAction(receipt))
        }
        _ => Err(EdgeError::Internal("unexpected operation variant")),
    }
}

async fn dispatch_attachment_op(
    service: &EdgeService,
    source: &dyn IssueSource,
    manifest: &IntegrationProviderManifest,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    operation: EdgeOperation,
) -> Result<EdgeOperationResult, EdgeError> {
    let EdgeOperation::DownloadAttachment {
        scope,
        attachment,
        max_bytes,
        destination,
        use_egress_stream,
    } = operation
    else {
        return Err(EdgeError::Internal("unexpected operation variant"));
    };
    service
        .registry
        .require_capability(&manifest.id, ProviderCapability::Attachments)?;
    let downloaded = execute_attachment_download(AttachmentExecInput {
        service,
        source,
        manifest,
        ctx,
        credential: cred,
        scope: &scope,
        attachment: &attachment,
        max_bytes,
        destination: &destination,
        use_egress_stream,
    })
    .await?;
    Ok(EdgeOperationResult::DownloadAttachment(downloaded))
}

fn derive_scope_key(operation: &EdgeOperation, explicit: Option<&str>) -> Option<String> {
    if let Some(key) = explicit.filter(|k| !k.is_empty()) {
        return Some(key.to_owned());
    }
    match operation {
        EdgeOperation::ListChangedItems { scope, .. }
        | EdgeOperation::FetchItemFull { scope, .. }
        | EdgeOperation::DownloadAttachment { scope, .. }
        | EdgeOperation::ApplyAction { scope, .. } => Some(scope.canonical_id.clone()),
        EdgeOperation::ValidateCredential | EdgeOperation::ListScopes { .. } => None,
    }
}
