//! Registered provider endpoints and validation of device and token responses.
use super::{INVALID, Result};
use crate::credentials::{SecretString, StagedSecretInput};
use crate::error::EdgeError;
use crate::protocol::{OAuthProgress, StageCredentialRequest};
use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use serde::Deserialize;
use time::{Duration, OffsetDateTime};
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
        if !self.has_scopes(id)
            || !self
                .token_type
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
        {
            return Err(INVALID);
        }
        let expires_at = match self.expires_in {
            Some(secs @ 1..=315360000) => Some(now + Duration::seconds(secs)),
            None if id == "github" => None,
            _ => return Err(INVALID),
        };
        let token = self.access_token.take().ok_or(INVALID)?;
        let secret = SecretString::new(token);
        if secret.expose().is_empty() || !secret.expose().bytes().all(|b| b.is_ascii_graphic()) {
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

impl TokenReply {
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

/// Expose only closed, local statuses. Descriptions and links are provider-controlled.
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
