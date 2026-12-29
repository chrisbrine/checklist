//! Registered provider endpoints and validation of device and token responses.
use super::{INVALID, Result};
use crate::credentials::{SecretString, StagedSecretInput};
use crate::error::EdgeError;
use crate::protocol::{OAuthProgress, StageCredentialRequest};
use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use serde::Deserialize;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use zeroize::Zeroize;

pub(super) struct Provider {
    pub(super) start: &'static str,
    pub(super) token: &'static str,
    pub(super) scope: &'static str,
}
pub(super) fn provider(id: &str) -> Result<Provider> {
    match id {
        "github" => Ok(Provider {
            start: "https://github.com/login/device/code",
            token: "https://github.com/login/oauth/access_token",
            scope: "repo read:org",
        }),
        "sentry" => Ok(Provider {
            start: "https://sentry.io/oauth/device/code/",
            token: "https://sentry.io/oauth/token/",
            scope: "org:read project:read event:read event:write",
        }),
        _ => Err(EdgeError::AppFlowUnsupported),
    }
}
pub(super) struct Grant {
    pub(super) handle: String,
    pub(super) owner: String,
    pub(super) provider: String,
    pub(super) client: String,
    pub(super) device_code: SecretString,
    pub(super) user_code: String,
    pub(super) expires: OffsetDateTime,
    pub(super) next: OffsetDateTime,
    pub(super) interval: i64,
}
impl Grant {
    pub(super) fn new(
        req: &StageCredentialRequest,
        client: String,
        r: DeviceReply,
        now: OffsetDateTime,
    ) -> Result<Self> {
        let (code, interval) = (SecretString::new(r.device_code), r.interval.unwrap_or(5));
        let ok_ch = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-';
        let raw = code.expose();
        if !(1..=1800).contains(&r.expires_in)
            || !(1..=1800).contains(&interval)
            || !(6..=20).contains(&r.user_code.len())
            || !r.user_code.bytes().all(ok_ch)
            || raw.is_empty()
            || raw.len() > 4096
            || raw == r.user_code
        {
            return Err(INVALID);
        }
        Ok(Self {
            handle: Uuid::new_v4().to_string(),
            owner: req.caller_principal.clone(),
            provider: req.provider_id.clone(),
            client,
            user_code: r.user_code,
            device_code: code,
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
#[derive(Deserialize)]
pub(super) struct DeviceReply {
    pub(super) device_code: String,
    pub(super) user_code: String,
    pub(super) expires_in: i64,
    pub(super) interval: Option<i64>,
}
#[derive(Deserialize)]
pub(super) struct TokenReply {
    pub(super) error: Option<String>,
    token_type: Option<String>,
    access_token: Option<String>,
    pub(super) scope: Option<String>,
    pub(super) expires_in: Option<i64>,
}
impl Drop for TokenReply {
    fn drop(&mut self) {
        self.access_token.zeroize();
    }
}
impl TokenReply {
    pub(super) fn credential(
        &mut self,
        id: &str,
        host: String,
        now: OffsetDateTime,
    ) -> Result<StagedSecretInput> {
        let bearer = self
            .token_type
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("bearer"));
        if !self.has_scopes(id) || !bearer {
            return Err(INVALID);
        }
        let expires_at = match self.expires_in {
            Some(secs @ 1..=315360000) => Some(now + Duration::seconds(secs)),
            None if id == "github" => None,
            _ => return Err(INVALID),
        };
        let secret = SecretString::new(self.access_token.take().ok_or(INVALID)?);
        let raw = secret.expose();
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(INVALID);
        }
        Ok(StagedSecretInput {
            credential_kind: CredentialKind::OauthToken,
            host,
            expires_at,
            account_hint: None,
            secret,
        })
    }
    pub(super) fn from_response(status: u16, raw: &[u8]) -> Result<Self> {
        let reply: Self = serde_json::from_slice(raw).map_err(|_| INVALID)?;
        match (status, reply.error.as_deref()) {
            (200, _) | (400, Some(_)) | (401, Some("invalid_client")) => Ok(reply),
            _ => Err(INVALID),
        }
    }
    fn has_scopes(&self, id: &str) -> bool {
        let scopes = self.scope.as_deref().unwrap_or("");
        let has = |s| scopes.split([',', ' ']).any(|granted| granted == s);
        match id {
            "github" => has("repo") && (has("read:org") || has("write:org") || has("admin:org")),
            "sentry" => has("org:read") && has("project:read") && has("event:write"),
            _ => false,
        }
    }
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
pub(super) fn registration_error(code: &str) -> OAuthProgress {
    match code {
        "device_flow_disabled" => OAuthProgress::DeviceFlowDisabled,
        "incorrect_client_credentials" | "invalid_client" => OAuthProgress::InvalidClient,
        "access_denied" => OAuthProgress::Denied,
        _ => OAuthProgress::RegistrationRejected,
    }
}
#[derive(Deserialize)]
struct StartEnvelope {
    error: Option<String>,
}
pub(super) fn start_error(status: u16, raw: &[u8]) -> Result<Option<OAuthProgress>> {
    if !matches!(status, 200 | 400 | 401 | 403) {
        return Err(INVALID);
    }
    let envelope: StartEnvelope = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    match envelope.error {
        Some(code) => Ok(Some(registration_error(&code))),
        None if status == 200 => Ok(None),
        None => Ok(Some(OAuthProgress::RegistrationRejected)),
    }
}
