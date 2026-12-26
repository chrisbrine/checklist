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

/// Boxed `Send` future returned by `AppFlowExchanger`.
pub type AppFlowFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Context provided to a provider's manifest/app-flow code exchanger inside the edge (§7.1).
pub struct AppFlowExchangeContext<'a> {
    pub manifest: &'a IntegrationProviderManifest,
    pub code: &'a str,
    pub configured_host: Option<&'a str>,
    pub correlation_id: &'a str,
    pub egress: &'a EgressHttpClient,
    pub rate_limiter: &'a RateLimitScheduler,
}

/// Exchanged app credential produced strictly inside the edge before AEAD staging.
pub struct AppFlowExchangeResult {
    pub secret: SecretString,
    pub credential_kind: CredentialKind,
    pub host: String,
    pub account_display: Option<String>,
    pub install_url: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
}

/// Provider hook exchanging a one-time app manifest code for an encrypted app credential (§7.1).
pub trait AppFlowExchanger: Send + Sync {
    /// Exchange `ctx.code` directly with the provider through `ctx.egress`.
    fn exchange<'a>(
        &'a self,
        ctx: &'a AppFlowExchangeContext<'a>,
    ) -> AppFlowFuture<'a, Result<AppFlowExchangeResult, EdgeError>>;
}

/// Reusable HTTPS app-flow code exchanger posting a manifest conversion request via `EgressHttpClient`.
pub struct JsonAppFlowExchanger {
    url_template: String,
    credential_kind: CredentialKind,
    default_host: String,
}

impl JsonAppFlowExchanger {
    /// Construct an HTTP JSON app-flow exchanger targeting `url_template`.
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
        let url = self.url_template.replace("{code}", ctx.code);
        let mut req = EgressRequest::get(url, ctx.correlation_id);
        req.method = Method::POST;
        req.configured_host = ctx.configured_host.map(str::to_owned);
        let response = ctx
            .egress
            .execute(ctx.manifest, req, ctx.rate_limiter)
            .await
            .map_err(|_| EdgeError::AppFlowFailed("app-flow exchange request failed"))?;
        if !(200..300).contains(&response.status) {
            return Err(EdgeError::AppFlowFailed("provider rejected app-flow code"));
        }
        let payload: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| EdgeError::AppFlowFailed("invalid app-flow exchange payload"))?;
        let secret = json_str_any(&payload, &["secret", "pem"])
            .ok_or(EdgeError::AppFlowFailed("app-flow response missing secret"))?;
        Ok(AppFlowExchangeResult {
            secret: SecretString::new(secret),
            credential_kind: self.credential_kind,
            host: ctx.configured_host.unwrap_or(&self.default_host).to_owned(),
            account_display: json_str_any(&payload, &["slug", "name"]),
            install_url: json_str_any(&payload, &["html_url", "install_url"]),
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

fn json_str_any(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| payload.get(*k).and_then(serde_json::Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
