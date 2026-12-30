//! One-use non-journaled credential staging (`POST /v1/integrations/credentials/stage`, §7.1).

use axum::http::HeaderMap;
use checklist_api_base::headers::{owner_headers, single as field};
use checklist_domain::identity::{Audience as A, Digest, identifier_valid};
use checklist_integration_core::{
    CredentialKind as Ck, IntegrationProviderManifest, IntegrationRefusalCode as R,
};
use checklist_integration_edge::{
    SavedOAuthCiphertext, StageCredentialRequest, StageCredentialResponse, StageMethodKind as Smk,
    encode_ciphertext_b64,
};
use checklist_store_admission::{CommandDigest, CommandId};
use checklist_store_core::{Error as StoreError, Lane, OwnerHeaders};
use checklist_store_identity::owner::OwnerAttempt;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, serde::rfc3339::option as opt_rfc3339};
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{
    credential_identity, parse_client_audience, require_integration_setup_authority,
};
use crate::error::{ApiError, ApiRes, bad, bad_req};
use crate::sanitize::{reject_raw_credential_str, zeroize_string};

pub const STAGE_CREDENTIAL_METHOD: &str = "integration_credential_stage";
const MAX_SECRET_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageInput {
    provider_id: String,
    method_kind: Smk,
    secret_payload: String,
    host: Option<String>,
    connection_id: Option<String>,
    credential_kind: Option<Ck>,
    account_hint: Option<String>,
    #[serde(default, with = "opt_rfc3339")]
    expires_at: Option<OffsetDateTime>,
}
impl Drop for StageInput {
    fn drop(&mut self) {
        zeroize_string(&mut self.secret_payload);
    }
}

pub(crate) async fn stage_credential(
    svc: &Svc,
    access: &str,
    h: &HeaderMap,
    raw: Value,
) -> ApiRes<StageCredentialResponse> {
    let caller = resolve_stage_caller(svc, access, h, &raw).await?;
    let mut i: StageInput =
        serde_json::from_value(raw).map_err(|_| bad_req("invalid staging payload"))?;
    if matches!(i.method_kind, Smk::OauthStart | Smk::OauthPoll) {
        crate::auth::require_owner_audience(access)?;
    }
    validate_meta(&i)?;
    let m = svc.registry.require_enabled(&i.provider_id)?;
    let kind = resolve_kind(m, i.method_kind, i.credential_kind)?;
    let (saved_oauth_client_id, saved_oauth_ciphertext) =
        load_saved_oauth_hint(svc, &m.id, &i).await?;
    let cid = Uuid::new_v4().to_string();
    tracing::info!(route = "stage_credential", provider_id = %i.provider_id, correlation_id = %cid, "staging");
    let mut req = StageCredentialRequest {
        correlation_id: cid,
        caller_principal: caller,
        provider_id: std::mem::take(&mut i.provider_id),
        method_kind: i.method_kind,
        credential_kind: kind,
        secret_payload: std::mem::take(&mut i.secret_payload),
        host: i.host.take(),
        account_hint: i.account_hint.take(),
        expires_at: i.expires_at,
        saved_oauth_client_id,
        saved_oauth_ciphertext,
    };
    let res = svc.edge.stage_credential(&req).await;
    zeroize_string(&mut req.secret_payload);
    res.map_err(ApiError::from)
}

async fn resolve_stage_caller(
    svc: &Svc,
    access: &str,
    h: &HeaderMap,
    raw: &Value,
) -> ApiRes<String> {
    match parse_client_audience(access)? {
        A::Owner => {
            verify_owner_ephemeral_proof(svc, access, h, STAGE_CREDENTIAL_METHOD, raw).await
        }
        A::Agent => {
            let ms = &["integration_connect", "integration_connection_edit"];
            Ok(
                require_integration_setup_authority(&svc.identity, access, ms)
                    .await?
                    .caller
                    .subject
                    .principal()
                    .to_owned(),
            )
        }
        A::Machine | A::Browser => Err(ApiError::browser_forbidden()),
    }
}

pub(crate) async fn verify_owner_ephemeral_proof(
    svc: &Svc,
    access: &str,
    h: &HeaderMap,
    method: &str,
    body: &Value,
) -> ApiRes<String> {
    let (sig, id, digest) = parse_owner_headers(h, method, body)?;
    let (mut tx, inst) = svc.store.primary().begin(Lane::Write).await?;
    let subj = svc
        .identity
        .check_access(&mut tx, access, A::Owner, inst.authority_epoch)
        .await?;
    let cred = credential_identity(&subj);
    let att = OwnerAttempt {
        method,
        project: None,
        id,
        digest,
        signature: Some(&sig),
        args: body,
    };
    svc.identity
        .credentials()
        .verify_owner_readonly(&mut tx, &cred, &att, None)
        .await
        .map_err(|_| ApiError::from(StoreError::OwnerProofRefused))?;
    checklist_store_identity::challenges::consume(&mut tx, sig.challenge_id)
        .await
        .map_err(|_| ApiError::from(StoreError::OwnerProofRefused))?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(subj.principal().to_owned())
}

fn parse_owner_headers(
    h: &HeaderMap,
    method: &str,
    body: &Value,
) -> ApiRes<(OwnerHeaders, CommandId, Digest)> {
    let refused = || ApiError::from(StoreError::OwnerProofRefused);
    let sig = owner_headers(h)?.ok_or_else(refused)?;
    let id: CommandId = field(h, "checklist-command-id")?
        .ok_or_else(refused)?
        .parse()
        .map_err(|_| bad("checklist-command-id", "invalid UUID"))?;
    let cd = CommandDigest::from_normalized(method, None, body)?;
    Ok((
        sig,
        id,
        Digest::from_slice(cd.bytes()).map_err(StoreError::from)?,
    ))
}

fn validate_meta(i: &StageInput) -> ApiRes<()> {
    for (k, v) in [
        ("provider_id", Some(i.provider_id.as_str())),
        ("host", i.host.as_deref()),
        ("connection_id", i.connection_id.as_deref()),
        ("account_hint", i.account_hint.as_deref()),
    ] {
        if let Some(s) = v {
            reject_raw_credential_str(k, s)?;
        }
    }
    if let Some(conn_id) = i.connection_id.as_deref() {
        if i.method_kind != Smk::OauthStart {
            return Err(bad("connection_id", "only supported for oauth_start"));
        }
        if !identifier_valid(conn_id) || conn_id.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(bad("connection_id", "invalid"));
        }
    }
    let len = i.secret_payload.trim().len();
    if len == 0 || len > MAX_SECRET_BYTES {
        return Err(bad("secret_payload", "1..=32768 bytes"));
    }
    Ok(())
}

async fn load_saved_oauth_hint(
    svc: &Svc,
    provider_id: &str,
    input: &StageInput,
) -> ApiRes<(Option<String>, Option<SavedOAuthCiphertext>)> {
    if input.method_kind != Smk::OauthStart || input.secret_payload != "start" {
        return Ok((None, None));
    }
    let store = svc.store.integrations();
    if let Some(client_id) = store.get_oauth_client_id(provider_id).await? {
        return Ok((Some(client_id), None));
    }
    let fallback = store
        .load_provider_oauth_ciphertext(provider_id, input.connection_id.as_deref())
        .await?
        .map(|meta| SavedOAuthCiphertext {
            connection_id: meta.connection_id,
            ciphertext_b64: encode_ciphertext_b64(&meta.ciphertext),
            key_version: meta.key_version,
        });
    Ok((None, fallback))
}

fn resolve_kind(m: &IntegrationProviderManifest, mk: Smk, explicit: Option<Ck>) -> ApiRes<Ck> {
    use Ck::{
        BotToken, FineGrainedPat, GithubAppInstallation, InternalIntegrationToken, OauthToken,
    };
    let token = |k: &Ck| matches!(k, FineGrainedPat | InternalIntegrationToken | BotToken);
    let chosen = match (mk, explicit) {
        (Smk::OauthStart | Smk::OauthPoll, None) => Some(OauthToken),
        (Smk::AppFlowCode, None | Some(GithubAppInstallation))
        | (Smk::Token, Some(GithubAppInstallation)) => Some(GithubAppInstallation),
        (Smk::Token, None) => m.credential_kinds.iter().copied().find(token),
        (Smk::Token, Some(k)) if token(&k) => Some(k),
        _ => return Err(bad("credential_kind", "unsupported staging override")),
    };
    chosen
        .filter(|k| m.credential_kinds.contains(k))
        .ok_or_else(|| {
            ApiError::refusal(
                R::IntegrationActionUnsupported,
                "unsupported kind",
                json!({ "provider_id": m.id }),
            )
        })
}

#[cfg(test)]
mod tests;
