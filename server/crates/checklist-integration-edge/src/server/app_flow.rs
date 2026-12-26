//! Edge-side app-flow / manifest code exchange abstractions (§7.1).

use std::future::Future;
use std::pin::Pin;

use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use reqwest::Method;
use time::OffsetDateTime;

use crate::credentials::SecretString;
use crate::egress::{EgressHttpClient, EgressRequest};
use crate::error::EdgeError;
use crate::rate_limit::RateLimitScheduler;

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

impl JsonAppFlowExchanger {
    pub fn new(
        url_template: impl Into<String>,
        credential_kind: CredentialKind,
        default_host: impl Into<String>,
    ) -> Self {
        Self {
            url_template: url_template.into(),
            credential_kind,
            default_host: default_host.into(),
        }
    }

    async fn exchange_app_flow(
        &self,
        ctx: &AppFlowExchangeContext<'_>,
    ) -> Result<AppFlowExchangeResult, EdgeError> {
        validate_app_flow_code(ctx.code)?;
        let mut req = EgressRequest::get(
            self.url_template.replace("{code}", ctx.code),
            ctx.correlation_id,
        );
        req.method = Method::POST;
        req.configured_host = ctx.configured_host.map(str::to_owned);
        let mut resp = ctx
            .egress
            .execute(ctx.manifest, req, ctx.rate_limiter)
            .await
            .map_err(|_| EdgeError::AppFlowFailed("app-flow exchange request failed"))?;
        if !(200..300).contains(&resp.status) {
            crate::auth::zeroize_bytes(&mut resp.body);
            return Err(EdgeError::AppFlowFailed("provider rejected app-flow code"));
        }
        let parsed: Result<serde_json::Value, _> = serde_json::from_slice(&resp.body);
        crate::auth::zeroize_bytes(&mut resp.body);
        let mut body =
            parsed.map_err(|_| EdgeError::AppFlowFailed("invalid app-flow exchange payload"))?;
        let secret = take_json_secret(&mut body)
            .ok_or(EdgeError::AppFlowFailed("app-flow response missing secret"))?;
        let install_url = json_str_any(&body, &["html_url", "install_url"]);
        let host = ctx.configured_host.unwrap_or(&self.default_host).to_owned();
        validate_install_url(ctx.manifest, install_url.as_deref(), Some(&host))?;
        Ok(AppFlowExchangeResult {
            secret: SecretString::new(secret),
            credential_kind: self.credential_kind,
            host,
            account_display: json_str_any(&body, &["slug", "name"]),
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

fn validate_app_flow_code(code: &str) -> Result<(), EdgeError> {
    let ok = !code.is_empty()
        && code.len() <= 256
        && code != "."
        && !code.contains("..")
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if !ok {
        return Err(EdgeError::BadRequest("invalid app-flow exchange code"));
    }
    Ok(())
}

fn validate_install_url(
    manifest: &IntegrationProviderManifest,
    install_url: Option<&str>,
    configured_host: Option<&str>,
) -> Result<(), EdgeError> {
    if let Some(url) = install_url
        && !manifest.url_allowed(url, configured_host)
    {
        return Err(EdgeError::AppFlowFailed(
            "provider returned disallowed install_url",
        ));
    }
    Ok(())
}

fn take_json_secret(payload: &mut serde_json::Value) -> Option<String> {
    let map = payload.as_object_mut()?;
    for key in ["secret", "pem"] {
        if let Some(serde_json::Value::String(val)) = map.get_mut(key)
            && !val.is_empty()
        {
            return Some(std::mem::take(val));
        }
    }
    None
}

fn json_str_any(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| payload.get(*k).and_then(serde_json::Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
