//! Credential staging, including the final one-use handle for an approved device grant.
use super::{AppFlowExchangeContext, EdgeService, http_io};
use crate::credentials::{HandleBinding, SecretString, StagedSecretInput};
use crate::error::EdgeError;
use crate::protocol::{StageCredentialRequest, StageCredentialResponse, StageMethodKind};
use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use time::OffsetDateTime;

impl EdgeService {
    pub async fn stage_credential(
        &self,
        req: StageCredentialRequest,
    ) -> Result<StageCredentialResponse, EdgeError> {
        let manifest = self.registry.require_enabled(&req.provider_id)?;
        if req.secret_payload.trim().is_empty() {
            return Err(EdgeError::BadRequest("secret_payload must not be empty"));
        }
        let binding = self.binding(req.caller_principal.clone(), req.provider_id.clone());
        if matches!(
            req.method_kind,
            StageMethodKind::OauthStart | StageMethodKind::OauthPoll
        ) {
            return self.device_authorization(manifest, req, binding).await;
        }
        let (staged, acct, install_url) = self.prepare_staged_secret(manifest, req).await?;
        self.save_staged(binding, staged, acct, install_url)
    }
    pub(super) fn save_staged(
        &self,
        binding: HandleBinding,
        staged: StagedSecretInput,
        account_display: Option<String>,
        install_url: Option<String>,
    ) -> Result<StageCredentialResponse, EdgeError> {
        let host = staged.host.clone();
        let r =
            self.handle_store
                .stage(&self.key_ring, binding, staged, OffsetDateTime::now_utc())?;
        Ok(StageCredentialResponse {
            oauth: None,
            editable_client_id: None,
            credential_handle: r.handle,
            expires_at: r.expires_at,
            host,
            account_display,
            install_url,
        })
    }
    async fn prepare_staged_secret(
        &self,
        manifest: &IntegrationProviderManifest,
        req: StageCredentialRequest,
    ) -> Result<(StagedSecretInput, Option<String>, Option<String>), EdgeError> {
        match req.method_kind {
            StageMethodKind::OauthStart | StageMethodKind::OauthPoll => {
                Err(EdgeError::AppFlowUnsupported)
            }
            StageMethodKind::Token => {
                validate_token_stage_kind(manifest, req.credential_kind)?;
                let host = http_io::resolve_stage_host(manifest, req.host.as_deref())?;
                let input = StagedSecretInput {
                    credential_kind: req.credential_kind,
                    secret: SecretString::new(req.secret_payload),
                    host,
                    account_hint: req.account_hint,
                    expires_at: req.expires_at,
                    oauth_client_id: None,
                };
                Ok((input, None, None))
            }
            StageMethodKind::AppFlowCode => {
                let ex = self
                    .app_flow_exchangers
                    .get(&req.provider_id)
                    .ok_or(EdgeError::AppFlowUnsupported)?;
                let ctx = AppFlowExchangeContext {
                    manifest,
                    code: req.secret_payload.trim(),
                    configured_host: req.host.as_deref(),
                    correlation_id: &req.correlation_id,
                    egress: &self.egress,
                    rate_limiter: &self.rate_limiter,
                };
                let out = ex.exchange(&ctx).await?;
                let host = http_io::resolve_stage_host(manifest, Some(&out.host))?;
                let input = StagedSecretInput {
                    credential_kind: out.credential_kind,
                    secret: out.secret,
                    host,
                    account_hint: out.account_display.clone().or(req.account_hint),
                    expires_at: out.expires_at.or(req.expires_at),
                    oauth_client_id: None,
                };
                Ok((input, out.account_display, out.install_url))
            }
        }
    }
}
fn validate_token_stage_kind(
    manifest: &IntegrationProviderManifest,
    kind: CredentialKind,
) -> Result<(), EdgeError> {
    if matches!(
        kind,
        CredentialKind::VaultReference | CredentialKind::OauthToken
    ) || !manifest.credential_kinds.contains(&kind)
    {
        return Err(EdgeError::BadRequest(
            "credential kind is not allowed for token staging",
        ));
    }
    Ok(())
}
