//! Owner-only RFC 8628 grants. Device secrets never cross the private edge boundary.
#[cfg(test)]
mod attachment_refresh_fixture;
#[cfg(test)]
mod attachment_refresh_tests;
#[cfg(test)]
mod bundle_tests;
mod device;
mod refresh;
#[cfg(test)]
mod refresh_tests;
use device::{DeviceReply, Grant};
#[cfg(test)]
mod tests;

use std::{collections::HashMap, sync::Mutex};

use checklist_integration_core::IntegrationProviderManifest;
use reqwest::{
    Method,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue, USER_AGENT},
};
use time::{Duration, OffsetDateTime};
use zeroize::Zeroizing;

use super::EdgeService;
use crate::credentials::HandleBinding;
use crate::egress::{EgressRequest, EgressResponse};
use crate::error::{EdgeError, EgressError};
use crate::protocol::{
    OAuthProgress, OAuthProviderSpec, OAuthTokenReply, StageCredentialRequest,
    StageCredentialResponse, StageMethodKind, is_valid_oauth_client_id, oauth_provider_spec,
};

const INVALID: EdgeError = EdgeError::AppFlowFailed("invalid device authorization response");
const MAX_PENDING: usize = 64;
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
type Result<T> = std::result::Result<T, EdgeError>;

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
        let cfg = self.clients.get(provider).map(String::as_str);
        if payload == "start" {
            return Ok(cfg);
        }
        let ok = |b: u8| b.is_ascii_alphanumeric() || b"-.".contains(&b);
        let client = payload
            .strip_prefix("start:")
            .filter(|id| (8..=64).contains(&id.len()) && id.bytes().all(ok));
        match (cfg, client) {
            (None, Some(id)) => Ok(Some(id)),
            _ => Err(EdgeError::BadRequest("invalid authorization start")),
        }
    }
    pub(super) fn configured_client(&self, provider: &str) -> Option<&str> {
        self.clients.get(provider).map(String::as_str)
    }
    pub(super) fn from_env() -> Self {
        let mut flows = Self::default();
        let env = [
            ("github", "CHECKLIST_GITHUB_OAUTH_CLIENT_ID"),
            ("sentry", "CHECKLIST_SENTRY_OAUTH_CLIENT_ID"),
        ];
        let pairs = env.into_iter().filter_map(|(p, k)| {
            Some((
                p,
                std::env::var(k)
                    .ok()
                    .filter(|id| is_valid_oauth_client_id(id))?,
            ))
        });
        flows.clients.extend(pairs);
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
        let mut gs = self.grants.lock().map_err(|_| INVALID)?;
        gs.retain(|_, g| g.expires > now);
        if gs.len() >= MAX_PENDING {
            return Err(EdgeError::HandleCapacityExceeded);
        }
        if now >= grant.expires {
            return Ok(OAuthProgress::Expired);
        }
        let p = grant.progress();
        gs.insert(grant.handle.clone(), grant);
        Ok(p)
    }
    fn restore(&self, mut grant: Grant, now: OffsetDateTime) {
        let Ok(mut gs) = self.grants.lock() else {
            return;
        };
        gs.retain(|_, g| g.expires > now);
        if now < grant.expires && gs.len() < MAX_PENDING {
            grant.next = now + Duration::seconds(grant.interval);
            gs.insert(grant.handle.clone(), grant);
        }
    }
    fn take(&self, req: &StageCredentialRequest, now: OffsetDateTime) -> Result<Poll> {
        let mut gs = self.grants.lock().map_err(|_| INVALID)?;
        gs.retain(|_, g| g.expires > now);
        let h = &req.secret_payload;
        let Some(g) = gs.get(h) else {
            return Ok(Poll::Expired);
        };
        if g.owner != req.caller_principal || g.provider != req.provider_id {
            return Ok(Poll::Expired);
        }
        if g.next > now {
            return Ok(Poll::Wait(g.progress(), g.expires));
        }
        Ok(Poll::Ready(gs.remove(h).ok_or(INVALID)?))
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
        let (spec, host, now) = (
            oauth_provider_spec(&manifest.id)?,
            device::authorization_host(manifest, &req)?,
            OffsetDateTime::now_utc(),
        );
        if req.method_kind == StageMethodKind::OauthStart {
            return self.start_grant(&req, manifest, host, &spec).await;
        }
        let grant = match self.oauth.take(&req, now)? {
            Poll::Expired => return Ok(progress(host, OAuthProgress::Expired, now)),
            Poll::Wait(st, exp) => return Ok(progress(host, st, exp)),
            Poll::Ready(g) => g,
        };
        let form = [
            ("client_id", grant.client.as_str()),
            ("device_code", grant.device_code.expose()),
            ("grant_type", GRANT_TYPE),
        ];
        let (status, raw) = match self.oauth_post(manifest, &req, spec.token, &form).await {
            Ok(p) if p.0 != 429 && p.0 < 500 => p,
            Ok(_) => {
                self.oauth.restore(grant, OffsetDateTime::now_utc());
                return Err(EdgeError::AppFlowFailed(
                    "device authorization request failed",
                ));
            }
            Err(err) => {
                self.oauth.restore(grant, OffsetDateTime::now_utc());
                return Err(err);
            }
        };
        let reply = OAuthTokenReply::from_device_response(status, &raw)?;
        self.finish_grant(binding, grant, host, reply, OffsetDateTime::now_utc())
    }
    async fn start_grant(
        &self,
        req: &StageCredentialRequest,
        m: &IntegrationProviderManifest,
        host: String,
        spec: &OAuthProviderSpec,
    ) -> Result<StageCredentialResponse> {
        let Some(id) = self.oauth.client_for_start(&m.id, &req.secret_payload)? else {
            return Ok(progress(
                host,
                OAuthProgress::Unavailable,
                OffsetDateTime::now_utc(),
            ));
        };
        let form = [("client_id", id), ("scope", spec.scope)];
        let (status, raw) = self.oauth_post(m, req, spec.start, &form).await?;
        let now = OffsetDateTime::now_utc();
        if let Some(reason) = device::start_error(status, &raw)? {
            return Ok(progress(host, reason, now));
        }
        let reply: DeviceReply = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
        let grant = Grant::new(req, id.to_owned(), reply, now)?;
        let expires = grant.expires;
        Ok(progress(host, self.oauth.save(grant, now)?, expires))
    }
    fn finish_grant(
        &self,
        binding: HandleBinding,
        grant: Grant,
        host: String,
        mut reply: OAuthTokenReply,
        now: OffsetDateTime,
    ) -> Result<StageCredentialResponse> {
        if grant.expires <= now {
            return Ok(progress(host, OAuthProgress::Expired, now));
        }
        if let Some(error) = reply.error.as_deref() {
            return self.oauth.provider_status(grant, host, error, now);
        }
        let staged =
            device::staged_oauth_secret(&mut reply, &grant.provider, &grant.client, host, now)?;
        self.save_staged(binding, staged, None, None)
    }
    async fn oauth_post(
        &self,
        m: &IntegrationProviderManifest,
        req: &StageCredentialRequest,
        url: &str,
        form: &[(&str, &str)],
    ) -> Result<(u16, Zeroizing<Vec<u8>>)> {
        let resp = self
            .oauth_post_raw(m, &req.correlation_id, url, form)
            .await
            .map_err(|_| EdgeError::AppFlowFailed("device authorization request failed"))?;
        Ok((resp.status, Zeroizing::new(resp.body)))
    }
    pub(super) async fn oauth_post_raw(
        &self,
        m: &IntegrationProviderManifest,
        correlation_id: &str,
        url: &str,
        form: &[(&str, &str)],
    ) -> std::result::Result<EgressResponse, EgressError> {
        let mut post = EgressRequest::get(url, correlation_id);
        (post.method, post.reject_redirects, post.max_response_bytes) =
            (Method::POST, true, 32 * 1024);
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
        let encoded =
            Zeroizing::new(serde_urlencoded::to_string(form).map_err(|_| EgressError::InvalidUrl)?);
        post.body = Some(encoded.as_bytes().to_vec());
        self.egress.execute(m, post, &self.rate_limiter).await
    }
}
