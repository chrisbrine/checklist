//! Encrypted OAuth token bundle and RFC 8628 device-flow helpers (`CL-1031`).

use std::fmt;

use checklist_integration_core::{CredentialKind, ResolvedCredential, SourceError};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime, serde::rfc3339::option as opt_rfc3339};
use zeroize::{Zeroize, Zeroizing};

use crate::error::EdgeError;

/// Proactive renewal margin before short-lived access token expiry (5 minutes).
pub const OAUTH_RENEWAL_MARGIN_SECONDS: i64 = 300;
pub(super) const MAX_TOKEN_BYTES: usize = 4096;
pub(super) const DEVICE_INVALID: EdgeError =
    EdgeError::AppFlowFailed("invalid device authorization response");

/// Fixed provider endpoints and requested scopes for RFC 8628 device flow and refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OAuthProviderSpec {
    pub start: &'static str,
    pub token: &'static str,
    pub scope: &'static str,
}

pub fn oauth_provider_spec(id: &str) -> Result<OAuthProviderSpec, EdgeError> {
    match id {
        "github" => Ok(OAuthProviderSpec {
            start: "https://github.com/login/device/code",
            token: "https://github.com/login/oauth/access_token",
            scope: "repo read:org",
        }),
        "sentry" => Ok(OAuthProviderSpec {
            start: "https://sentry.io/oauth/device/code/",
            token: "https://sentry.io/oauth/token/",
            scope: "org:read project:read event:read event:write",
        }),
        _ => Err(EdgeError::AppFlowUnsupported),
    }
}

pub(super) fn is_valid_oauth_token(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= MAX_TOKEN_BYTES && raw.bytes().all(|b| b.is_ascii_graphic())
}

pub fn is_valid_oauth_client_id(raw: &str) -> bool {
    (1..=128).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Strict format check for owner-supplied and persisted public device-flow client IDs (`CL-1041`).
pub fn is_valid_public_device_client_id(raw: &str) -> bool {
    (8..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
}

/// Encrypted OAuth credential bundle stored inside `credential_ciphertext` (zero SQL migration).
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthTokenBundle {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub access_expires_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub refresh_expires_at: Option<OffsetDateTime>,
}

impl Drop for OAuthTokenBundle {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl fmt::Debug for OAuthTokenBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthTokenBundle([REDACTED])")
    }
}

impl OAuthTokenBundle {
    /// Parse either an encrypted JSON `OAuthTokenBundle` or a legacy bare access token string.
    pub fn parse_or_legacy(
        raw: &str,
        legacy_expires_at: Option<OffsetDateTime>,
    ) -> Result<Self, EdgeError> {
        if raw.trim_start().starts_with('{') {
            let bundle: Self =
                serde_json::from_str(raw).map_err(|_| EdgeError::CredentialDecryptFailed)?;
            let valid = is_valid_oauth_token(&bundle.access_token)
                && bundle
                    .refresh_token
                    .as_deref()
                    .is_none_or(is_valid_oauth_token)
                && bundle
                    .client_id
                    .as_deref()
                    .is_none_or(is_valid_oauth_client_id);
            return valid
                .then_some(bundle)
                .ok_or(EdgeError::CredentialDecryptFailed);
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EdgeError::CredentialDecryptFailed);
        }
        Ok(Self {
            access_token: trimmed.to_owned(),
            refresh_token: None,
            client_id: None,
            access_expires_at: legacy_expires_at,
            refresh_expires_at: None,
        })
    }

    fn needs_proactive_refresh(&self, observed_at: OffsetDateTime) -> bool {
        self.refresh_token.is_some()
            && self.access_expires_at.is_some_and(|exp| {
                exp <= observed_at + Duration::seconds(OAUTH_RENEWAL_MARGIN_SECONDS)
            })
    }

    pub fn encode_json(&self) -> Result<Zeroizing<String>, EdgeError> {
        serde_json::to_string(self)
            .map(Zeroizing::new)
            .map_err(|_| EdgeError::CredentialEncryptFailed)
    }

    /// Resolve the `(refresh_token, client_id)` pair required to execute a refresh grant.
    pub fn refresh_inputs<'a>(
        &'a self,
        fallback_client_id: Option<&'a str>,
    ) -> Result<(&'a str, &'a str), EdgeError> {
        let refresh = self.refresh_token.as_deref().ok_or_else(|| {
            EdgeError::Source(SourceError::CredentialExpired {
                expired_at: self.access_expires_at,
                message: "OAuth credential has no refresh token".into(),
            })
        })?;
        let client_id = self
            .client_id
            .as_deref()
            .or(fallback_client_id)
            .ok_or_else(|| {
                EdgeError::Source(SourceError::CredentialExpired {
                    expired_at: self.refresh_expires_at,
                    message: "OAuth client ID unavailable for token refresh".into(),
                })
            })?;
        Ok((refresh, client_id))
    }
}

/// Least-privilege resolved credential passed to provider adapters plus refresh metadata.
pub struct ResolvedEdgeCred {
    pub cred: ResolvedCredential,
    pub renewable_refresh_expires: Option<Option<OffsetDateTime>>,
    pub proactive_refresh: bool,
}

/// Build a least-privilege `ResolvedEdgeCred` from decrypted ciphertext plaintext.
pub fn resolve_ciphertext_credential(
    (kind, plain, host): (CredentialKind, &str, &str),
    (account_hint, expires_at, observed_at): (Option<&str>, Option<OffsetDateTime>, OffsetDateTime),
) -> Result<ResolvedEdgeCred, EdgeError> {
    let (mut cred, renewable_refresh_expires, proactive_refresh) =
        if kind == CredentialKind::OauthToken {
            let b = OAuthTokenBundle::parse_or_legacy(plain, expires_at)?;
            let renew = b.refresh_token.is_some().then_some(b.refresh_expires_at);
            let proactive = b.needs_proactive_refresh(observed_at);
            let mut c = ResolvedCredential::new(kind, &b.access_token, host);
            c.expires_at = b.access_expires_at;
            (c, renew, proactive)
        } else {
            let mut c = ResolvedCredential::new(kind, plain, host);
            c.expires_at = expires_at;
            (c, None, false)
        };
    cred.account_hint = account_hint.map(str::to_owned);
    Ok(ResolvedEdgeCred {
        cred,
        renewable_refresh_expires,
        proactive_refresh,
    })
}

/// True when an upstream provider auth error should trigger reactive OAuth token refresh.
pub const fn is_refreshable_auth_error(err: &EdgeError) -> bool {
    matches!(
        err,
        EdgeError::Source(
            SourceError::CredentialExpired { .. } | SourceError::CredentialRejected { .. }
        )
    )
}

#[derive(Deserialize)]
pub struct OAuthDeviceReply {
    pub device_code: String,
    pub user_code: String,
    pub expires_in: i64,
    pub interval: Option<i64>,
}

impl OAuthDeviceReply {
    pub fn validate(&self) -> Result<i64, EdgeError> {
        let interval = self.interval.unwrap_or(5);
        let ok_ch = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-';
        if !(1..=1800).contains(&self.expires_in)
            || !(1..=1800).contains(&interval)
            || !(6..=20).contains(&self.user_code.len())
            || !self.user_code.bytes().all(ok_ch)
            || self.device_code.is_empty()
            || self.device_code.len() > MAX_TOKEN_BYTES
            || self.device_code == self.user_code
        {
            return Err(DEVICE_INVALID);
        }
        Ok(interval)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOAuthCiphertext {
    pub connection_id: String,
    pub ciphertext_b64: String,
    pub key_version: i16,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OAuthProgress {
    Unavailable,
    DeviceFlowDisabled,
    InvalidClient,
    RegistrationRejected,
    Denied,
    Expired,
    Pending {
        poll_handle: String,
        user_code: String,
        interval: i64,
    },
}
impl OAuthProgress {
    pub const fn is_registration_failure(&self) -> bool {
        matches!(
            self,
            Self::DeviceFlowDisabled | Self::InvalidClient | Self::RegistrationRejected
        )
    }
}

pub fn oauth_registration_error(code: &str) -> OAuthProgress {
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

pub fn oauth_start_error(status: u16, raw: &[u8]) -> Result<Option<OAuthProgress>, EdgeError> {
    if !matches!(status, 200 | 400 | 401 | 403) {
        return Err(DEVICE_INVALID);
    }
    let envelope: StartEnvelope = serde_json::from_slice(raw).map_err(|_| DEVICE_INVALID)?;
    match envelope.error {
        Some(code) => Ok(Some(oauth_registration_error(&code))),
        None if status == 200 => Ok(None),
        None => Ok(Some(OAuthProgress::RegistrationRejected)),
    }
}
