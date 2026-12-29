//! Credential resolution and leased `IssueSource` dispatch inside `checklist-integration-edge`.
use checklist_integration_core::{
    ChangedItemsRequest, CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, DownloadedAttachment,
    EdgeRequestContext, IntegrationProviderManifest, IssueSource, ProviderCapability,
    ResolvedCredential, SourceError,
};
use time::OffsetDateTime;

use crate::credentials::CredentialAad;
use crate::error::EdgeError;
use crate::logging::EdgeOperationLabel as OpLbl;
use crate::protocol::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeExecuteResponse, EdgeOperation as Op,
    EdgeOperationResult as Res, ManagedAttachmentTarget, decode_ciphertext_b64,
};
use crate::server::EdgeService;
use crate::server::attachment::execute_attachment_download;

pub(crate) const fn operation_label(op: &Op) -> OpLbl {
    match op {
        Op::ValidateCredential => OpLbl::ValidateCredential,
        Op::ListScopes { .. } | Op::DiscoverScopes(_) => OpLbl::ListScopes,
        Op::ListChangedItems { .. } => OpLbl::ListChangedItems,
        Op::FetchItemFull { .. } => OpLbl::FetchItemFull,
        Op::DownloadAttachment { .. } => OpLbl::DownloadAttachment,
        Op::ApplyAction { .. } => OpLbl::ApplyAction,
    }
}
pub(crate) enum ExecuteHttpReply {
    Json(EdgeExecuteResponse),
    Binary(DownloadedAttachment, Vec<u8>),
}
pub(crate) struct DispatchCtx<'a> {
    pub(crate) service: &'a EdgeService,
    pub(crate) source: &'a dyn IssueSource,
    pub(crate) manifest: &'a IntegrationProviderManifest,
    pub(crate) req_ctx: &'a EdgeRequestContext,
    pub(crate) cred: &'a ResolvedCredential,
}
pub(crate) async fn execute_operation(
    svc: &EdgeService,
    req: EdgeExecuteRequest,
) -> Result<EdgeExecuteResponse, EdgeError> {
    match execute_for_http(svc, req).await? {
        ExecuteHttpReply::Json(resp) => Ok(resp),
        ExecuteHttpReply::Binary(_, _) => Err(EdgeError::BadRequest("use HTTP bridge route")),
    }
}
pub(crate) async fn execute_for_http(
    svc: &EdgeService,
    req: EdgeExecuteRequest,
) -> Result<ExecuteHttpReply, EdgeError> {
    let source = svc.registry.operational_source(&req.provider_id)?;
    let manifest = svc.registry.require_enabled(&req.provider_id)?;
    let cred =
        resolve_credential(svc, &req.provider_id, &req.correlation_id, &req.credential).await?;
    if !manifest.host_allowed(&cred.host, Some(&cred.host)) {
        return Err(EdgeError::BadRequest("credential host not allowlisted"));
    }
    let scope_key = derive_scope_key(&req.operation, req.scope_key.as_deref());
    let req_ctx = EdgeRequestContext {
        correlation_id: req.correlation_id.clone(),
        host: cred.host.clone(),
        observed_at: OffsetDateTime::now_utc(),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    };
    let dctx = DispatchCtx {
        service: svc,
        source: source.as_ref(),
        manifest,
        req_ctx: &req_ctx,
        cred: &cred,
    };
    let (pid, sref) = (&req.provider_id, scope_key.as_deref());
    let fut = svc.rate_limiter.with_permit(pid, sref, async {
        let res = dispatch_for_http(&dctx, req.operation).await;
        if let Err(EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(until),
            ..
        })) = &res
        {
            svc.rate_limiter.record_backoff(pid, sref, *until);
        }
        res
    });
    match crate::rate_limit::scope_active_limiter(&svc.rate_limiter, fut).await?? {
        DispatchedReply::Result(result) => Ok(ExecuteHttpReply::Json(EdgeExecuteResponse {
            correlation_id: req.correlation_id,
            provider_id: req.provider_id,
            result,
        })),
        DispatchedReply::Binary(dl, bytes) => Ok(ExecuteHttpReply::Binary(dl, bytes)),
    }
}
enum DispatchedReply {
    Result(Res),
    Binary(DownloadedAttachment, Vec<u8>),
}
async fn resolve_credential(
    svc: &EdgeService,
    pid: &str,
    cid: &str,
    input: &EdgeCredentialInput,
) -> Result<ResolvedCredential, EdgeError> {
    match input {
        EdgeCredentialInput::Ciphertext {
            connection_id,
            credential_kind,
            ciphertext_b64,
            key_version,
            host,
            account_hint,
            expires_at,
        } => {
            let ct = decode_ciphertext_b64(ciphertext_b64)?;
            if ct.first().copied().map(i16::from) != Some(*key_version) {
                return Err(EdgeError::CredentialDecryptFailed);
            }
            let aad = CredentialAad {
                server_id: svc.server_id,
                store_incarnation: svc.store_incarnation,
                connection_id,
                provider_id: pid,
            };
            let secret = svc.key_ring.decrypt(&aad, &ct)?;
            let mut cred = ResolvedCredential::new(*credential_kind, secret.expose(), host);
            (cred.account_hint, cred.expires_at) = (account_hint.clone(), *expires_at);
            Ok(cred)
        }
        EdgeCredentialInput::VaultReference {
            vault_secret_name,
            host,
            account_hint,
        } => {
            let vault = svc.vault.as_ref().ok_or_else(|| {
                EdgeError::Source(SourceError::VaultUnavailable {
                    message: "vault secret resolver is not configured".into(),
                })
            })?;
            let secret = vault.resolve_secret(vault_secret_name, cid).await?;
            let mut cred =
                ResolvedCredential::new(CredentialKind::VaultReference, secret.expose(), host);
            cred.account_hint = account_hint.clone();
            Ok(cred)
        }
    }
}
async fn dispatch_for_http(d: &DispatchCtx<'_>, op: Op) -> Result<DispatchedReply, EdgeError> {
    if let Op::DownloadAttachment {
        scope,
        attachment,
        max_bytes,
        destination,
        use_egress_stream,
    } = op
    {
        d.service
            .registry
            .require_capability(&d.manifest.id, ProviderCapability::Attachments)?;
        let is_bridge = matches!(destination, ManagedAttachmentTarget::BridgeResponse);
        let opts = (max_bytes, &destination, use_egress_stream);
        let (dl, bytes) = execute_attachment_download(d, (&scope, &attachment), opts).await?;
        return Ok(if is_bridge {
            DispatchedReply::Binary(dl, bytes)
        } else {
            DispatchedReply::Result(Res::DownloadAttachment(dl))
        });
    }
    dispatch_source_op(d, op).await.map(DispatchedReply::Result)
}
async fn dispatch_source_op(d: &DispatchCtx<'_>, op: Op) -> Result<Res, EdgeError> {
    let (reg, s, c, k) = (&d.service.registry, d.source, d.req_ctx, d.cred);
    match op {
        Op::ValidateCredential => Ok(Res::ValidateCredential(s.validate_credential(c, k).await?)),
        Op::ListScopes {
            query,
            cursor,
            limit,
        } => Ok(Res::ListScopes(
            s.list_scopes(c, k, query.as_deref(), cursor.as_deref(), limit)
                .await?,
        )),
        Op::DiscoverScopes(request) => {
            let mut page = s.discover_scopes(c, k, &request).await?;
            checklist_integration_gitea::git_remote::project_discovery(&request, &mut page);
            Ok(Res::ListScopes(page))
        }
        Op::ListChangedItems {
            scope,
            cursor,
            filters,
            limit,
        } => {
            reg.require_capability(&d.manifest.id, ProviderCapability::Intake)?;
            let req = ChangedItemsRequest {
                scope: &scope,
                cursor: &cursor,
                filters: &filters,
                limit,
            };
            Ok(Res::ListChangedItems(
                s.list_changed_items(c, k, req).await?,
            ))
        }
        other => dispatch_item_or_action(d, other).await,
    }
}
async fn dispatch_item_or_action(d: &DispatchCtx<'_>, op: Op) -> Result<Res, EdgeError> {
    let (reg, s, c, k) = (&d.service.registry, d.source, d.req_ctx, d.cred);
    match op {
        Op::FetchItemFull { scope, external_id } => {
            reg.require_capability(&d.manifest.id, ProviderCapability::FullFetch)?;
            Ok(Res::FetchItemFull(Box::new(
                s.fetch_item_full(c, k, &scope, &external_id).await?,
            )))
        }
        Op::ApplyAction {
            scope,
            external_id,
            action,
        } => {
            reg.require_action_supported(&d.manifest.id, action.kind)?;
            Ok(Res::ApplyAction(
                s.apply_action(c, k, &scope, &external_id, &action).await?,
            ))
        }
        _ => Err(EdgeError::Internal("unexpected attachment operation")),
    }
}
fn derive_scope_key(operation: &Op, explicit: Option<&str>) -> Option<String> {
    if let Some(key) = explicit.filter(|k| !k.is_empty()) {
        return Some(key.to_owned());
    }
    match operation {
        Op::ListChangedItems { scope, .. }
        | Op::FetchItemFull { scope, .. }
        | Op::DownloadAttachment { scope, .. }
        | Op::ApplyAction { scope, .. } => Some(scope.canonical_id.clone()),
        Op::ValidateCredential | Op::ListScopes { .. } | Op::DiscoverScopes(_) => None,
    }
}
