//! Owner-only RFC 8628 grants. Device secrets never cross the private edge boundary.
mod device;
use device::{DeviceReply, Provider, TokenReply, provider};

#[cfg(test)]
mod tests;

use std::{collections::HashMap, sync::Mutex};

use checklist_integration_core::IntegrationProviderManifest;
use reqwest::{
    Method,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue, USER_AGENT},
};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::EdgeService;
use crate::credentials::{HandleBinding, SecretString};
use crate::egress::EgressRequest;
use crate::error::EdgeError;
use crate::protocol::{
    OAuthProgress, StageCredentialRequest, StageCredentialResponse, StageMethodKind,
};

const INVALID: EdgeError = EdgeError::AppFlowFailed("invalid device authorization response");
const MAX_PENDING: usize = 64;
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
type Result<T> = std::result::Result<T, EdgeError>;

struct Grant {
    handle: String,
    owner: String,
    provider: String,
    client: String,
    device_code: SecretString,
    user_code: String,
    expires: OffsetDateTime,
    next: OffsetDateTime,
    interval: i64,
}

impl Grant {
    fn new(
        req: &StageCredentialRequest,
        client: String,
        reply: DeviceReply,
        now: OffsetDateTime,
    ) -> Result<Self> {
        let code = SecretString::new(reply.device_code);
        let interval = reply.interval.unwrap_or(5);
        let valid_char = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-';
        if !(1..=1800).contains(&reply.expires_in)
            || !(1..=1800).contains(&interval)
            || !(6..=20).contains(&reply.user_code.len())
            || !reply.user_code.bytes().all(valid_char)
            || code.expose().is_empty()
            || code.expose().len() > 4096
            || code.expose() == reply.user_code
        {
            return Err(INVALID);
        }
        Ok(Self {
            handle: Uuid::new_v4().to_string(),
            owner: req.caller_principal.clone(),
            provider: req.provider_id.clone(),
            client,
            user_code: reply.user_code,
            device_code: code,
            expires: now + Duration::seconds(reply.expires_in),
            next: now + Duration::seconds(interval),
            interval,
        })
    }

    fn progress(&self) -> OAuthProgress {
        OAuthProgress::Pending {
            poll_handle: self.handle.clone(),
            user_code: self.user_code.clone(),
            interval: self.interval,
        }
    }
}

enum Poll {
    Expired,
    Wait(OAuthProgress, OffsetDateTime),
    Ready(Grant),
}

#[derive(Default)]
pub(super) struct DeviceFlows {
    clients: HashMap<&'static str, String>,
    grants: Mutex<HashMap<String, Grant>>,
}

impl DeviceFlows {
    fn client_for_start<'a>(&'a self, provider: &str, payload: &'a str) -> Result<Option<&'a str>> {
        let configured = self.clients.get(provider).map(String::as_str);
        if payload == "start" {
            return Ok(configured);
        }
        // A signed owner may supply a public registration for this grant only.
        // Never override a deployment registration or accept a token as the ID.
        let client = payload.strip_prefix("start:").filter(|id| {
            (8..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
        });
        match (configured, client) {
            (None, Some(id)) => Ok(Some(id)),
            _ => Err(EdgeError::BadRequest("invalid authorization start")),
        }
    }

    pub(super) fn from_env() -> Self {
        let mut flows = Self::default();
        let valid_id = |id: &String| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        let configured = [
            ("github", "CHECKLIST_GITHUB_OAUTH_CLIENT_ID"),
            ("sentry", "CHECKLIST_SENTRY_OAUTH_CLIENT_ID"),
        ];
        flows
            .clients
            .extend(configured.into_iter().filter_map(|(provider, key)| {
                Some((provider, std::env::var(key).ok().filter(valid_id)?))
            }));
        flows
    }

    fn provider_status(
        &self,
        mut grant: Grant,
        host: String,
        error: &str,
        now: OffsetDateTime,
    ) -> Result<StageCredentialResponse> {
        let expires = grant.expires;
        let status = match error {
            "authorization_pending" | "slow_down" => {
                grant.interval += 5 * i64::from(error == "slow_down");
                grant.next = now + Duration::seconds(grant.interval);
                self.save(grant, now)?
            }
            "access_denied"
            | "device_flow_disabled"
            | "incorrect_client_credentials"
            | "invalid_client" => device::registration_error(error),
            "expired_token" | "token_expired" => OAuthProgress::Expired,
            _ => return Err(INVALID),
        };
        Ok(progress(host, status, expires))
    }

    fn save(&self, grant: Grant, now: OffsetDateTime) -> Result<OAuthProgress> {
        let mut grants = self.grants.lock().map_err(|_| INVALID)?;
        grants.retain(|_, g| g.expires > now);
        if grants.len() >= MAX_PENDING {
            return Err(EdgeError::HandleCapacityExceeded);
        }
        if now >= grant.expires {
            return Ok(OAuthProgress::Expired);
        }
        let progress = grant.progress();
        grants.insert(grant.handle.clone(), grant);
        Ok(progress)
    }

    fn take(&self, req: &StageCredentialRequest, now: OffsetDateTime) -> Result<Poll> {
        let mut grants = self.grants.lock().map_err(|_| INVALID)?;
        grants.retain(|_, g| g.expires > now);
        let handle = &req.secret_payload;
        let Some(g) = grants.get(handle) else {
            return Ok(Poll::Expired);
        };
        if g.owner != req.caller_principal || g.provider != req.provider_id {
            return Ok(Poll::Expired);
        }
        if g.next > now {
            return Ok(Poll::Wait(g.progress(), g.expires));
        }
        Ok(Poll::Ready(grants.remove(handle).ok_or(INVALID)?))
    }
}

fn progress(
    host: String,
    oauth: OAuthProgress,
    expires_at: OffsetDateTime,
) -> StageCredentialResponse {
    StageCredentialResponse {
        oauth: Some(oauth),
        credential_handle: String::new(),
        expires_at,
        host,
        account_display: None,
        install_url: None,
    }
}

impl EdgeService {
    pub(super) async fn device_authorization(
        &self,
        manifest: &IntegrationProviderManifest,
        req: StageCredentialRequest,
        binding: HandleBinding,
    ) -> Result<StageCredentialResponse> {
        let spec = provider(&manifest.id)?;
        let host = device::authorization_host(manifest, &req)?;
        let now = OffsetDateTime::now_utc();
        if req.method_kind == StageMethodKind::OauthStart {
            return self.start_grant(&req, manifest, host, &spec).await;
        }
        let grant = match self.oauth.take(&req, now)? {
            Poll::Expired => return Ok(progress(host, OAuthProgress::Expired, now)),
            Poll::Wait(status, expires) => return Ok(progress(host, status, expires)),
            Poll::Ready(g) => g,
        };
        let form = [
            ("client_id", grant.client.as_str()),
            ("device_code", grant.device_code.expose()),
            ("grant_type", GRANT_TYPE),
        ];
        let (status, raw) = self.oauth_post(manifest, &req, spec.token, &form).await?;
        let reply: TokenReply = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
        if status != 200 && !(status == 400 && reply.error.is_some()) {
            return Err(INVALID);
        }
        self.finish_grant(binding, grant, host, reply, OffsetDateTime::now_utc())
    }

    async fn start_grant(
        &self,
        req: &StageCredentialRequest,
        manifest: &IntegrationProviderManifest,
        host: String,
        spec: &Provider,
    ) -> Result<StageCredentialResponse> {
        let Some(id) = self
            .oauth
            .client_for_start(&manifest.id, &req.secret_payload)?
        else {
            return Ok(progress(
                host,
                OAuthProgress::Unavailable,
                OffsetDateTime::now_utc(),
            ));
        };
        let form = [("client_id", id), ("scope", spec.scope)];
        let (status, raw) = self.oauth_post(manifest, req, spec.start, &form).await?;
        let now = OffsetDateTime::now_utc();
        if let Some(reason) = device::start_error(status, &raw)? {
            return Ok(progress(host, reason, now));
        }
        let reply = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
        let grant = Grant::new(req, id.to_owned(), reply, now)?;
        let expires = grant.expires;
        Ok(progress(host, self.oauth.save(grant, now)?, expires))
    }

    fn finish_grant(
        &self,
        binding: HandleBinding,
        grant: Grant,
        host: String,
        mut reply: TokenReply,
        now: OffsetDateTime,
    ) -> Result<StageCredentialResponse> {
        if grant.expires <= now {
            return Ok(progress(host, OAuthProgress::Expired, now));
        }
        if let Some(error) = reply.error.as_deref() {
            return self.oauth.provider_status(grant, host, error, now);
        }
        let staged = reply.credential(&grant.provider, host, now)?;
        self.save_staged(binding, staged, None, None)
    }

    async fn oauth_post(
        &self,
        manifest: &IntegrationProviderManifest,
        req: &StageCredentialRequest,
        url: &str,
        form: &[(&str, &str)],
    ) -> Result<(u16, Zeroizing<Vec<u8>>)> {
        let mut post = EgressRequest::get(url, &req.correlation_id);
        post.method = Method::POST;
        post.reject_redirects = true;
        post.max_response_bytes = 32 * 1024;
        post.headers
            .insert(ACCEPT, HeaderValue::from_static("application/json"));
        post.headers.insert(
            USER_AGENT,
            HeaderValue::from_static("checklist-integration-edge"),
        );
        post.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        post.body = Some(
            serde_urlencoded::to_string(form)
                .map_err(|_| INVALID)?
                .into_bytes(),
        );
        let response = self
            .egress
            .execute(manifest, post, &self.rate_limiter)
            .await
            .map_err(|_| EdgeError::AppFlowFailed("device authorization request failed"))?;
        Ok((response.status, Zeroizing::new(response.body)))
    }
}
