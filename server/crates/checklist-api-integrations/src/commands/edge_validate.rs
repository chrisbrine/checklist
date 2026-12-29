//! Shared edge credential handle consumption, loading, and validation helpers.

use std::fmt;

use checklist_integration_core::{
    CredentialKind, IntegrationReasonCode as Rc, IntegrationRefusalCode as R, ValidatedAccount,
};
use checklist_integration_edge::{
    ConsumeHandleRequest, EdgeClientError as Ece, EdgeCredentialInput as Eci, EdgeExecuteRequest,
    EdgeOperation, EdgeOperationResult, ProvisionWebhookSecretRequest, decode_ciphertext_b64,
    encode_ciphertext_b64,
};
use checklist_store_integrations::{ConnectionRecord, ConnectionState as Cs, CredentialStorage};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::error::{ApiError, ApiRes, bad_edge_reply, bad_req, conflict};
use crate::sanitize::zeroize_string;

/// One-time webhook secret returned ephemerally on live `no-store` responses (never persisted).
pub struct EphemeralWebhookSecret {
    secret: String,
    link_id: String,
}
impl EphemeralWebhookSecret {
    pub fn expose_secret(&self) -> &str {
        &self.secret
    }
    pub fn webhook_path(&self) -> String {
        format!("/v1/integrations/webhooks/gitea/{}", self.link_id)
    }
}
impl Drop for EphemeralWebhookSecret {
    fn drop(&mut self) {
        zeroize_string(&mut self.secret);
    }
}
impl fmt::Debug for EphemeralWebhookSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EphemeralWebhookSecret([REDACTED])")
    }
}

pub(crate) async fn provision_link_webhook(
    svc: &Svc,
    provider_id: &str,
    link_id: &str,
) -> ApiRes<(Vec<u8>, EphemeralWebhookSecret)> {
    if !svc
        .registry
        .require_enabled(provider_id)?
        .capabilities
        .webhook_nudge
    {
        let d = json!({ "provider_id": provider_id });
        return Err(ApiError::refusal(
            R::IntegrationActionUnsupported,
            "webhook_nudge unsupported",
            d,
        ));
    }
    let req = ProvisionWebhookSecretRequest {
        correlation_id: Uuid::new_v4().to_string(),
        provider_id: provider_id.to_owned(),
        link_id: link_id.to_owned(),
    };
    let resp = svc.edge.provision_webhook_secret(&req).await?;
    let ct = decode_ciphertext_b64(&resp.webhook_secret_ciphertext_b64)
        .map_err(|_| bad_req("bad webhook ciphertext"))?;
    let sec = EphemeralWebhookSecret {
        secret: resp.webhook_secret.clone(),
        link_id: link_id.to_owned(),
    };
    Ok((ct, sec))
}

pub(crate) enum EdgeValidationOutcome {
    InstallationMissing,
    Fatal(ApiError),
}

pub(crate) struct ConsumedMaterial {
    pub storage: CredentialStorage,
    pub edge_cred: Eci,
    pub kind: CredentialKind,
    pub host: String,
    pub expires_at: Option<OffsetDateTime>,
    pub oauth_client_id: Option<String>,
}

pub(crate) async fn execute_edge(
    svc: &Svc,
    prov: &str,
    scope_key: Option<String>,
    credential: Eci,
    operation: EdgeOperation,
) -> ApiRes<EdgeOperationResult> {
    let req = EdgeExecuteRequest {
        correlation_id: Uuid::new_v4().to_string(),
        provider_id: prov.to_owned(),
        scope_key,
        credential,
        operation,
    };
    Ok(svc.edge.execute(&req).await?.result)
}

pub(crate) async fn consume_staged_handle(
    svc: &Svc,
    prov: &str,
    cid: &str,
    handle: &str,
    principal: &str,
) -> ApiRes<ConsumedMaterial> {
    let req = ConsumeHandleRequest {
        correlation_id: Uuid::new_v4().to_string(),
        caller_principal: principal.to_owned(),
        provider_id: prov.to_owned(),
        connection_id: cid.to_owned(),
        credential_handle: handle.to_owned(),
    };
    let c = svc.edge.consume_handle(&req).await?;
    let ct = decode_ciphertext_b64(&c.credential_ciphertext_b64).map_err(|_| bad_req("bad ct"))?;
    let edge_cred = Eci::Ciphertext {
        connection_id: cid.to_owned(),
        credential_kind: c.credential_kind,
        ciphertext_b64: c.credential_ciphertext_b64,
        key_version: c.credential_key_version,
        host: c.host.clone(),
        account_hint: c.account_hint,
        expires_at: c.expires_at,
    };
    let storage = CredentialStorage::Ciphertext {
        ciphertext: ct,
        key_version: c.credential_key_version,
    };
    Ok(ConsumedMaterial {
        storage,
        edge_cred,
        kind: c.credential_kind,
        host: c.host,
        expires_at: c.expires_at,
        oauth_client_id: c.oauth_client_id,
    })
}

pub(crate) async fn validate_via_edge(
    svc: &Svc,
    prov: &str,
    credential: Eci,
) -> Result<ValidatedAccount, EdgeValidationOutcome> {
    validate_with_rotation(svc, prov, credential, false).await
}

async fn validate_with_rotation(
    svc: &Svc,
    prov: &str,
    credential: Eci,
    allow_rotation: bool,
) -> Result<ValidatedAccount, EdgeValidationOutcome> {
    let req = EdgeExecuteRequest {
        correlation_id: Uuid::new_v4().to_string(),
        provider_id: prov.to_owned(),
        scope_key: None,
        credential,
        operation: EdgeOperation::ValidateCredential,
    };
    let reply = if allow_rotation {
        svc.edge.execute(&req).await
    } else {
        svc.edge.without_rotation_store().execute(&req).await
    };
    match reply {
        Ok(r) => match r.result {
            EdgeOperationResult::ValidateCredential(a) => Ok(a),
            _ => Err(EdgeValidationOutcome::Fatal(bad_edge_reply())),
        },
        Err(Ece::EdgeRefused {
            reason_code: Some(Rc::InstallationMissing),
            ..
        }) => Err(EdgeValidationOutcome::InstallationMissing),
        Err(Ece::EdgeRefused {
            reason_code,
            missing_permissions,
            message,
            ..
        }) if reason_code.is_some_and(|r| r.is_account_level()) => {
            Err(EdgeValidationOutcome::Fatal(ApiError::validation_failed(
                reason_code,
                missing_permissions,
                message,
            )))
        }
        Err(err) => Err(EdgeValidationOutcome::Fatal(ApiError::from(err))),
    }
}

pub(crate) async fn require_valid_account(
    svc: &Svc,
    prov: &str,
    cred: Eci,
    allow_rotation: bool,
) -> ApiRes<ValidatedAccount> {
    match validate_with_rotation(svc, prov, cred, allow_rotation).await {
        Ok(a) if a.missing_permissions.is_empty() => Ok(a),
        Ok(a) => Err(ApiError::validation_failed(
            Some(Rc::PermissionMissing),
            a.missing_permissions,
            "missing perms",
        )),
        Err(EdgeValidationOutcome::InstallationMissing) => Err(ApiError::validation_failed(
            Some(Rc::InstallationMissing),
            Vec::new(),
            "not installed",
        )),
        Err(EdgeValidationOutcome::Fatal(e)) => Err(e),
    }
}

pub(crate) async fn load_usable_connection_credential(
    svc: &Svc,
    cid: &str,
) -> ApiRes<(ConnectionRecord, Eci)> {
    let store = svc.store.integrations();
    let conn = store.get_connection(cid).await?;
    if conn.state == Cs::Revoked {
        return Err(conflict("revoked", json!({ "connection_id": cid })));
    }
    let _ = svc.registry.require_enabled(&conn.provider_id)?;
    let stored = store
        .load_connection_credential(cid)
        .await?
        .ok_or_else(|| conflict("no credential", json!({ "connection_id": cid })))?;
    let hint = Some(conn.account_display.clone());
    let cred = match stored {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } => Eci::Ciphertext {
            connection_id: conn.id.clone(),
            credential_kind: conn.credential_kind,
            ciphertext_b64: encode_ciphertext_b64(&ciphertext),
            key_version,
            host: conn.host.clone(),
            account_hint: hint,
            expires_at: conn.expires_at,
        },
        CredentialStorage::VaultSecret { vault_secret_name } => Eci::VaultReference {
            vault_secret_name,
            host: conn.host.clone(),
            account_hint: hint,
        },
    };
    Ok((conn, cred))
}
