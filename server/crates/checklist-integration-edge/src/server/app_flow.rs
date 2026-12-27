//! Edge-side app-flow / manifest code exchange abstractions (§7.1).

use std::{future::Future, pin::Pin};

use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use checklist_integration_github::encode_app_conversion_payload;
use reqwest::Method;
use reqwest::header::{ACCEPT, HeaderName, HeaderValue, USER_AGENT};
use time::OffsetDateTime;

use crate::egress::{EgressHttpClient, EgressRequest};
use crate::{credentials::SecretString, error::EdgeError, rate_limit::RateLimitScheduler};

const UA: &str = concat!("checklist-integration-edge/", env!("CARGO_PKG_VERSION"));
const GH_ACCEPT: &str = "application/vnd.github+json";
const SECRET_KEYS: [&str; 4] = ["pem", "secret", "client_secret", "webhook_secret"];

pub type AppFlowFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct AppFlowExchangeContext<'a> {
    pub manifest: &'a IntegrationProviderManifest,
    pub code: &'a str,
    pub configured_host: Option<&'a str>,
    pub correlation_id: &'a str,
    pub egress: &'a EgressHttpClient,
    pub rate_limiter: &'a RateLimitScheduler,
}

pub struct AppFlowExchangeResult {
    pub secret: SecretString,
    pub credential_kind: CredentialKind,
    pub host: String,
    pub account_display: Option<String>,
    pub install_url: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
}

pub trait AppFlowExchanger: Send + Sync {
    fn exchange<'a>(
        &'a self,
        ctx: &'a AppFlowExchangeContext<'a>,
    ) -> AppFlowFuture<'a, Result<AppFlowExchangeResult, EdgeError>>;
}

pub struct JsonAppFlowExchanger {
    url_template: String,
    credential_kind: CredentialKind,
    default_host: String,
}

struct ZeroizingJson(serde_json::Value);
impl Drop for ZeroizingJson {
    fn drop(&mut self) {
        scrub_json_secrets(&mut self.0);
    }
}

fn scrub_json_secrets(val: &mut serde_json::Value) {
    let Some(map) = val.as_object_mut() else {
        return;
    };
    for key in SECRET_KEYS {
        if let Some(serde_json::Value::String(s)) = map.get_mut(key) {
            let mut raw = std::mem::take(s).into_bytes();
            crate::auth::zeroize_bytes(&mut raw);
        }
    }
}

impl JsonAppFlowExchanger {
    pub fn new(url: impl Into<String>, kind: CredentialKind, host: impl Into<String>) -> Self {
        Self {
            url_template: url.into(),
            credential_kind: kind,
            default_host: host.into(),
        }
    }

    async fn exchange_app_flow(
        &self,
        ctx: &AppFlowExchangeContext<'_>,
    ) -> Result<AppFlowExchangeResult, EdgeError> {
        validate_app_flow_code(ctx.code)?;
        let req = build_req(&self.url_template, ctx);
        let mut resp = ctx
            .egress
            .execute(ctx.manifest, req, ctx.rate_limiter)
            .await
            .map_err(|_| EdgeError::AppFlowFailed("app-flow exchange request failed"))?;
        if !(200..300).contains(&resp.status) {
            crate::auth::zeroize_bytes(&mut resp.body);
            return Err(EdgeError::AppFlowFailed("provider rejected app-flow code"));
        }
        let parsed = serde_json::from_slice::<serde_json::Value>(&resp.body);
        crate::auth::zeroize_bytes(&mut resp.body);
        let mut body = ZeroizingJson(
            parsed.map_err(|_| EdgeError::AppFlowFailed("invalid app-flow exchange payload"))?,
        );
        let host = ctx.configured_host.unwrap_or(&self.default_host).to_owned();
        let raw_url = json_str_any(&body.0, &["html_url", "install_url"]);
        check_url(ctx.manifest, raw_url.as_deref(), Some(&host))?;
        let (secret, account_display, install_url) =
            extract_fields(self.credential_kind, &mut body.0, raw_url)?;
        check_url(ctx.manifest, install_url.as_deref(), Some(&host))?;
        Ok(AppFlowExchangeResult {
            secret,
            credential_kind: self.credential_kind,
            host,
            account_display,
            install_url,
            expires_at: None,
        })
    }
}

impl AppFlowExchanger for JsonAppFlowExchanger {
    fn exchange<'a>(
        &'a self,
        ctx: &'a AppFlowExchangeContext<'a>,
    ) -> AppFlowFuture<'a, Result<AppFlowExchangeResult, EdgeError>> {
        Box::pin(self.exchange_app_flow(ctx))
    }
}

fn build_req(template: &str, ctx: &AppFlowExchangeContext<'_>) -> EgressRequest {
    let mut req = EgressRequest::get(template.replace("{code}", ctx.code), ctx.correlation_id);
    req.method = Method::POST;
    req.configured_host = ctx.configured_host.map(str::to_owned);
    let h = &mut req.headers;
    h.insert(ACCEPT, HeaderValue::from_static(GH_ACCEPT));
    h.insert(USER_AGENT, HeaderValue::from_static(UA));
    let pin = &ctx.manifest.api_version_pin;
    if let Some(k) = pin.header_name.as_deref()
        && let Ok(name) = HeaderName::from_bytes(k.as_bytes())
        && let Ok(val) = HeaderValue::from_str(&pin.version_value)
    {
        h.insert(name, val);
    }
    req
}

fn extract_fields(
    kind: CredentialKind,
    body: &mut serde_json::Value,
    raw_url: Option<String>,
) -> Result<(SecretString, Option<String>, Option<String>), EdgeError> {
    if kind == CredentialKind::GithubAppInstallation {
        let bad = || EdgeError::AppFlowFailed("invalid GitHub App conversion payload");
        let conv = encode_app_conversion_payload(body)
            .map_err(|_| bad())?
            .ok_or_else(bad)?;
        return Ok((
            SecretString::new(conv.secret_json),
            conv.account_display,
            conv.install_url.or(raw_url),
        ));
    }
    let s = take_json_secret(body).ok_or(EdgeError::AppFlowFailed("app-flow missing secret"))?;
    Ok((
        SecretString::new(s),
        json_str_any(body, &["slug", "name"]),
        raw_url,
    ))
}

fn validate_app_flow_code(c: &str) -> Result<(), EdgeError> {
    let ok = !c.is_empty() && c.len() <= 256 && c != "." && !c.contains("..");
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    (ok && c.bytes().all(valid))
        .then_some(())
        .ok_or(EdgeError::BadRequest("invalid app-flow exchange code"))
}

fn check_url(
    m: &IntegrationProviderManifest,
    u: Option<&str>,
    h: Option<&str>,
) -> Result<(), EdgeError> {
    if u.is_some_and(|url| !m.url_allowed(url, h)) {
        return Err(EdgeError::AppFlowFailed("disallowed install_url"));
    }
    Ok(())
}

fn take_json_secret(payload: &mut serde_json::Value) -> Option<String> {
    let map = payload.as_object_mut()?;
    ["secret", "pem"]
        .into_iter()
        .find_map(|k| match map.get_mut(k)? {
            serde_json::Value::String(v) if !v.is_empty() => Some(std::mem::take(v)),
            _ => None,
        })
}

fn json_str_any(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| payload.get(*k).and_then(serde_json::Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
