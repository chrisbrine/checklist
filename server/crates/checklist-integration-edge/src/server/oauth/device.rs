//! Device-flow grant state and validation of provider start/token replies.
use super::Result;
use crate::credentials::{SecretString, StagedSecretInput};
use crate::error::EdgeError;
pub(super) use crate::protocol::{
    OAuthDeviceReply as DeviceReply, OAuthProgress, OAuthTokenReply, StageCredentialRequest,
    is_valid_public_device_client_id, oauth_registration_error as registration_error,
    oauth_start_error as start_error,
};
use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub(super) struct Grant {
    pub(super) handle: String,
    pub(super) owner: String,
    pub(super) provider: String,
    pub(super) client: String,
    pub(super) from_saved: bool,
    pub(super) device_code: SecretString,
    pub(super) user_code: String,
    pub(super) expires: OffsetDateTime,
    pub(super) next: OffsetDateTime,
    pub(super) interval: i64,
}
impl Grant {
    pub(super) fn new(
        req: &StageCredentialRequest,
        (client, from_saved): (String, bool),
        r: DeviceReply,
        now: OffsetDateTime,
    ) -> Result<Self> {
        let interval = r.validate()?;
        Ok(Self {
            handle: Uuid::new_v4().to_string(),
            owner: req.caller_principal.clone(),
            provider: req.provider_id.clone(),
            client,
            from_saved,
            user_code: r.user_code,
            device_code: SecretString::new(r.device_code),
            expires: now + Duration::seconds(r.expires_in),
            next: now + Duration::seconds(interval),
            interval,
        })
    }
    pub(super) fn progress(&self) -> OAuthProgress {
        OAuthProgress::Pending {
            poll_handle: self.handle.clone(),
            user_code: self.user_code.clone(),
            interval: self.interval,
        }
    }
}
pub(super) fn staged_oauth_secret(
    reply: &mut OAuthTokenReply,
    provider_id: &str,
    client_id: &str,
    host: String,
    now: OffsetDateTime,
) -> Result<StagedSecretInput> {
    let (encoded, expires_at) = reply.into_device_secret(provider_id, client_id, now)?;
    let persisted_client_id =
        is_valid_public_device_client_id(client_id).then(|| client_id.to_owned());
    Ok(StagedSecretInput {
        credential_kind: CredentialKind::OauthToken,
        host,
        expires_at,
        account_hint: None,
        secret: SecretString::new((*encoded).clone()),
        oauth_client_id: persisted_client_id,
    })
}
pub(super) fn authorization_host(
    manifest: &IntegrationProviderManifest,
    req: &StageCredentialRequest,
) -> Result<String> {
    if req.credential_kind != CredentialKind::OauthToken
        || !manifest.credential_kinds.contains(&req.credential_kind)
        || req.account_hint.is_some()
        || req.expires_at.is_some()
    {
        return Err(EdgeError::BadRequest(
            "unsupported device authorization parameters",
        ));
    }
    let host = super::super::http_io::resolve_stage_host(manifest, None)?;
    if req
        .host
        .as_ref()
        .is_some_and(|h| !h.eq_ignore_ascii_case(&host))
    {
        return Err(EdgeError::BadRequest("unexpected authorization host"));
    }
    Ok(host)
}
