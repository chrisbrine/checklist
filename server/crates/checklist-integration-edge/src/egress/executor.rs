//! `OutboundHttp` implementation routing provider adapters through `EgressHttpClient`.
use std::sync::Arc;

use checklist_integration_core::{
    AttachmentSink, DownloadedAttachment, IntegrationProviderManifest, OutboundHttp,
    OutboundHttpRequest, OutboundHttpResponse, SourceError, SourceFuture,
};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, Url};

use crate::egress::{EgressHttpClient, EgressRequest};
use crate::error::EgressError;
use crate::rate_limit::{RateLimitScheduler, active_limiter};

pub(crate) struct EdgeEgressExecutor {
    egress: EgressHttpClient,
    manifest: IntegrationProviderManifest,
    fallback: Arc<RateLimitScheduler>,
}
impl EdgeEgressExecutor {
    pub(crate) fn new(egress: EgressHttpClient, manifest: IntegrationProviderManifest) -> Self {
        Self {
            egress,
            manifest,
            fallback: Arc::new(RateLimitScheduler::default()),
        }
    }
    fn limiter(&self) -> Arc<RateLimitScheduler> {
        active_limiter().unwrap_or_else(|| Arc::clone(&self.fallback))
    }
    fn to_egress(&self, r: OutboundHttpRequest) -> Result<EgressRequest, SourceError> {
        let bad = |field, m: &str| SourceError::InvalidInput {
            field,
            message: m.into(),
        };
        let method = Method::from_bytes(r.method.as_bytes()).map_err(|_| bad("method", "bad"))?;
        let mut headers = HeaderMap::with_capacity(r.headers.len());
        for (k, v) in r.headers {
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| bad("header", "name"))?;
            let mut val = HeaderValue::from_str(&v).map_err(|_| bad("header", "value"))?;
            let sens = matches!(
                name.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "private-token" | "x-api-key"
            );
            val.set_sensitive(sens);
            headers.append(name, val);
        }
        let mut req = EgressRequest::get(self.rewrite_pinned_gitea_port(r.url), r.correlation_id);
        (
            req.method,
            req.pass_through_redirects,
            req.headers,
            req.body,
        ) = (method, r.pass_through_redirects, headers, r.body);
        (req.max_response_bytes, req.configured_host, req.scope_key) =
            (r.max_response_bytes, r.configured_host, r.scope_key);
        Ok(req)
    }
    fn rewrite_pinned_gitea_port(&self, raw_url: String) -> String {
        let Some(pin) = (self.manifest.id == "gitea")
            .then(|| self.egress.pinned_gitea())
            .flatten()
        else {
            return raw_url;
        };
        let Ok(mut parsed) = Url::parse(&raw_url) else {
            return raw_url;
        };
        let ok = parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(&pin.host));
        if parsed.scheme() == "https" && parsed.port().is_none() && ok {
            let _ = parsed.set_port(Some(pin.port));
            return parsed.to_string();
        }
        raw_url
    }
}
impl OutboundHttp for EdgeEgressExecutor {
    fn execute<'a>(
        &'a self,
        req: OutboundHttpRequest,
    ) -> SourceFuture<'a, Result<OutboundHttpResponse, SourceError>> {
        Box::pin(async move {
            let lim = self.limiter();
            let resp = self
                .egress
                .execute(&self.manifest, self.to_egress(req)?, &lim)
                .await
                .map_err(map_err)?;
            let headers = resp
                .headers
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().into(), v.to_str().ok()?.into())))
                .collect();
            Ok(OutboundHttpResponse {
                status: resp.status,
                headers,
                body: resp.body,
            })
        })
    }
    fn stream_attachment<'a>(
        &'a self,
        mut req: OutboundHttpRequest,
        filename: &'a str,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        Box::pin(async move {
            req.pass_through_redirects = false;
            let lim = self.limiter();
            self.egress
                .stream_attachment(&self.manifest, self.to_egress(req)?, filename, sink, &lim)
                .await
        })
    }
}
fn map_err(err: EgressError) -> SourceError {
    match err {
        EgressError::RateLimited { retry_after_at } => SourceError::RateLimited {
            retry_after_at,
            message: "external provider rate limited request".into(),
        },
        EgressError::ResponseTooLarge { max_bytes } => SourceError::ProviderUnreachable {
            status: Some(413),
            message: format!("response exceeded {max_bytes} byte cap"),
        },
        other => SourceError::ProviderUnreachable {
            status: None,
            message: other.to_string(),
        },
    }
}
