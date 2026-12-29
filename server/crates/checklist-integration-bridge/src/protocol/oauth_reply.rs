//! Device-flow token reply parsing and RFC 6749 §6 refresh response validation (`CL-1031`).

use checklist_integration_core::SourceError;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use time::{Duration, OffsetDateTime};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{EdgeError, EgressError};
use crate::protocol::oauth_bundle::{
    DEVICE_INVALID, OAuthTokenBundle, is_valid_oauth_client_id, is_valid_oauth_token,
};
use crate::protocol::{ResponseRateHeaders, extract_backoff_until};

const MAX_TTL_SECONDS: i64 = 315_360_000;

/// Raw JSON reply returned by GitHub/Sentry token endpoints for device flow and refresh grants.
#[derive(Deserialize)]
pub struct OAuthTokenReply {
    pub error: Option<String>,
    token_type: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    scope: Option<String>,
    expires_in: Option<i64>,
    refresh_token_expires_in: Option<i64>,
}

impl Drop for OAuthTokenReply {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl OAuthTokenReply {
    pub fn from_device_response(status: u16, raw: &[u8]) -> Result<Self, EdgeError> {
        let reply: Self = serde_json::from_slice(raw).map_err(|_| DEVICE_INVALID)?;
        match (status, reply.error.as_deref()) {
            (200, _) | (400, Some(_)) | (401, Some("invalid_client")) => Ok(reply),
            _ => Err(DEVICE_INVALID),
        }
    }

    /// Convert an approved device-flow reply into `(staged_secret_payload, connection_expires_at)`.
    pub fn into_device_secret(
        &mut self,
        provider_id: &str,
        client_id: &str,
        now: OffsetDateTime,
    ) -> Result<(Zeroizing<String>, Option<OffsetDateTime>), EdgeError> {
        if !self.is_bearer() || !self.has_scopes(provider_id) {
            return Err(DEVICE_INVALID);
        }
        let access_exp = parse_ttl_expiry(
            self.expires_in,
            provider_id == "github",
            now,
            DEVICE_INVALID,
        )?;
        let refresh_exp =
            parse_ttl_expiry(self.refresh_token_expires_in, true, now, DEVICE_INVALID)?;
        let access_token = take_valid_token(&mut self.access_token, DEVICE_INVALID)?;
        let refresh_token = take_opt_valid_token(&mut self.refresh_token, DEVICE_INVALID)?;
        stage_device_bundle(
            (access_token, refresh_token),
            client_id,
            (access_exp, refresh_exp),
        )
    }

    fn has_scopes(&self, provider_id: &str) -> bool {
        let scopes = self.scope.as_deref().unwrap_or("");
        let has = |s| scopes.split([',', ' ']).any(|granted| granted == s);
        match provider_id {
            "github" => has("repo") && (has("read:org") || has("write:org") || has("admin:org")),
            "sentry" => has("org:read") && has("project:read") && has("event:write"),
            _ => false,
        }
    }

    fn is_bearer(&self) -> bool {
        self.token_type
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
    }
}

fn stage_device_bundle(
    (mut access_token, mut refresh_token): (Zeroizing<String>, Option<Zeroizing<String>>),
    client_id: &str,
    (access_expires_at, refresh_expires_at): (Option<OffsetDateTime>, Option<OffsetDateTime>),
) -> Result<(Zeroizing<String>, Option<OffsetDateTime>), EdgeError> {
    let has_refresh = refresh_token.is_some();
    if !has_refresh && !access_token.starts_with('{') {
        return Ok((access_token, access_expires_at));
    }
    if has_refresh && !is_valid_oauth_client_id(client_id) {
        return Err(DEVICE_INVALID);
    }
    let bundle = OAuthTokenBundle {
        access_token: std::mem::take(&mut *access_token),
        refresh_token: refresh_token.as_mut().map(|rt| std::mem::take(&mut **rt)),
        client_id: has_refresh.then(|| client_id.to_owned()),
        access_expires_at,
        refresh_expires_at: has_refresh.then_some(refresh_expires_at).flatten(),
    };
    let conn_expiry = if has_refresh {
        bundle.refresh_expires_at
    } else {
        bundle.access_expires_at
    };
    Ok((bundle.encode_json()?, conn_expiry))
}

/// Validate a `grant_type=refresh_token` HTTP response (including 429/5xx) and rotate the bundle.
pub fn decode_oauth_refresh_response(
    (status, headers, body): (u16, &HeaderMap, &[u8]),
    (provider_id, reset_hint, client_id): (&str, Option<&str>, &str),
    prior: &OAuthTokenBundle,
    now: OffsetDateTime,
) -> Result<OAuthTokenBundle, EdgeError> {
    if status == 429 {
        let meta = ResponseRateHeaders {
            status: 429,
            headers,
            reset_header_hint: reset_hint,
        };
        return Err(EdgeError::Source(SourceError::RateLimited {
            retry_after_at: extract_backoff_until(&meta, now),
            message: "provider rate limited OAuth token refresh".into(),
        }));
    }
    if status >= 500 {
        return Err(refresh_unreachable(
            status,
            "provider server error during OAuth token refresh",
        ));
    }
    apply_refresh_response((status, body), provider_id, client_id, prior, now)
}

pub fn map_oauth_refresh_egress_err(err: EgressError) -> EdgeError {
    match err {
        EgressError::RateLimited { retry_after_at } => {
            EdgeError::Source(SourceError::RateLimited {
                retry_after_at,
                message: "provider rate limited OAuth token refresh".into(),
            })
        }
        other => EdgeError::Source(SourceError::ProviderUnreachable {
            status: None,
            message: format!("OAuth token refresh request failed: {other}"),
        }),
    }
}

fn apply_refresh_response(
    (status, raw): (u16, &[u8]),
    provider_id: &str,
    client_id: &str,
    prior: &OAuthTokenBundle,
    now: OffsetDateTime,
) -> Result<OAuthTokenBundle, EdgeError> {
    let invalid = || refresh_unreachable(status, "invalid OAuth refresh response");
    let mut reply: OAuthTokenReply = serde_json::from_slice(raw).map_err(|_| invalid())?;
    if let Some(code) = reply.error.as_deref() {
        return Err(classify_refresh_error(
            code,
            status,
            prior.refresh_expires_at,
        ));
    }
    if status != 200 || !reply.is_bearer() {
        return Err(invalid());
    }
    if reply.scope.as_deref().is_some_and(|s| !s.trim().is_empty())
        && !reply.has_scopes(provider_id)
    {
        return Err(EdgeError::Source(SourceError::CredentialRejected {
            message: "OAuth refresh response downgraded required scopes".into(),
        }));
    }
    build_rotated_bundle(&mut reply, provider_id, client_id, prior, (status, now))
}

fn build_rotated_bundle(
    reply: &mut OAuthTokenReply,
    provider_id: &str,
    client_id: &str,
    prior: &OAuthTokenBundle,
    (status, now): (u16, OffsetDateTime),
) -> Result<OAuthTokenBundle, EdgeError> {
    let invalid = || refresh_unreachable(status, "malformed OAuth refresh payload");
    let access_expires_at =
        parse_ttl_expiry(reply.expires_in, provider_id == "github", now, invalid())?;
    let parsed_refresh_exp =
        parse_ttl_expiry(reply.refresh_token_expires_in, true, now, invalid())?;
    let mut access_token = take_valid_token(&mut reply.access_token, invalid())?;
    let prior_rt = prior.refresh_token.as_deref().ok_or_else(invalid)?;
    let (mut refresh_token, rotated) =
        match take_opt_valid_token(&mut reply.refresh_token, invalid())? {
            Some(new_rt) => {
                let changed = new_rt.as_str() != prior_rt;
                (new_rt, changed)
            }
            None => (Zeroizing::new(prior_rt.to_owned()), false),
        };
    let refresh_expires_at =
        parsed_refresh_exp.or_else(|| (!rotated).then_some(prior.refresh_expires_at).flatten());
    Ok(OAuthTokenBundle {
        access_token: std::mem::take(&mut *access_token),
        refresh_token: Some(std::mem::take(&mut *refresh_token)),
        client_id: Some(client_id.to_owned()),
        access_expires_at,
        refresh_expires_at,
    })
}

fn classify_refresh_error(
    code: &str,
    status: u16,
    refresh_expires_at: Option<OffsetDateTime>,
) -> EdgeError {
    match code {
        "invalid_grant"
        | "bad_refresh_token"
        | "expired_token"
        | "token_expired"
        | "invalid_client"
        | "incorrect_client_credentials"
        | "unauthorized_client" => EdgeError::Source(SourceError::CredentialExpired {
            expired_at: refresh_expires_at,
            message: "OAuth refresh token expired or invalid; reauthorize account".into(),
        }),
        "access_denied" => EdgeError::Source(SourceError::CredentialRejected {
            message: "OAuth authorization was revoked; reauthorize account".into(),
        }),
        _ => refresh_unreachable(status, "OAuth token refresh returned provider error"),
    }
}

fn refresh_unreachable(status: u16, message: &str) -> EdgeError {
    EdgeError::Source(SourceError::ProviderUnreachable {
        status: Some(status),
        message: message.to_owned(),
    })
}

fn parse_ttl_expiry(
    expires_in: Option<i64>,
    allow_missing: bool,
    now: OffsetDateTime,
    err: EdgeError,
) -> Result<Option<OffsetDateTime>, EdgeError> {
    match expires_in {
        Some(secs) if (1..=MAX_TTL_SECONDS).contains(&secs) => {
            Ok(Some(now + Duration::seconds(secs)))
        }
        None if allow_missing => Ok(None),
        _ => Err(err),
    }
}

fn take_valid_token(
    slot: &mut Option<String>,
    err: EdgeError,
) -> Result<Zeroizing<String>, EdgeError> {
    take_opt_valid_token(slot, err.clone())?.ok_or(err)
}

fn take_opt_valid_token(
    slot: &mut Option<String>,
    err: EdgeError,
) -> Result<Option<Zeroizing<String>>, EdgeError> {
    let Some(raw) = slot.take() else {
        return Ok(None);
    };
    let token = Zeroizing::new(raw);
    is_valid_oauth_token(&token)
        .then_some(Some(token))
        .ok_or(err)
}
