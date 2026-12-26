//! Egress redirect loop, HTTP client construction, error classification and audit logging.

use std::sync::Arc;
use std::time::Instant;

use checklist_integration_core::{IntegrationProviderManifest, SourceError};
use reqwest::{Client, Response, StatusCode, Url};
use time::OffsetDateTime;

use super::{
    CONNECT_TIMEOUT, EgressHttpClient, EgressRequest, MAX_REDIRECT_HOPS, READ_TIMEOUT, redirect,
    validate_target_url,
};
use crate::client::{base_http_client_builder, parse_ca_pem_bundle};
use crate::error::EgressError;
use crate::logging::{EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, emit_audit_log};
use crate::rate_limit::{RateLimitScheduler, ResponseRateHeaders};

pub(super) async fn run_redirect_chain(
    client: &EgressHttpClient,
    manifest: &IntegrationProviderManifest,
    request: &EgressRequest,
    rate_limiter: &RateLimitScheduler,
) -> Result<(Response, String, usize), EgressError> {
    let mut current_url = Url::parse(&request.url).map_err(|_| EgressError::InvalidUrl)?;
    let (mut current_host, mut current_port) = validate_target_url(
        &current_url,
        manifest,
        request.configured_host.as_deref(),
        client.pinned_gitea(),
    )?;
    let mut hop_state = redirect::RedirectHopState {
        method: request.method.clone(),
        headers: request.headers.clone(),
        body: request.body.clone(),
    };
    let mut redirects = 0usize;
    loop {
        let response = send_single_hop(
            client,
            &manifest.id,
            &current_url,
            (&current_host, current_port),
            &hop_state,
        )
        .await?;
        let status = response.status();
        let retry_until = record_hop_rate_limit(manifest, request, rate_limiter, &response);
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(EgressError::RateLimited {
                retry_after_at: retry_until,
            });
        }
        if !redirect::is_redirect_status(status) {
            return Ok((response, current_host, redirects));
        }
        let current_hp = redirect::HostPort {
            host: &current_host,
            port: current_port,
        };
        let (next_url, next_host, next_port) = advance_redirect(
            client,
            manifest,
            request.configured_host.as_deref(),
            (&current_url, current_hp),
            (&response, redirects),
            &mut hop_state,
        )?;
        current_url = next_url;
        current_host = next_host;
        current_port = next_port;
        redirects += 1;
    }
}

async fn send_single_hop(
    client: &EgressHttpClient,
    provider_id: &str,
    url: &Url,
    target: (&str, u16),
    hop: &redirect::RedirectHopState,
) -> Result<Response, EgressError> {
    let http = client.select_client(provider_id, target.0, target.1);
    let mut builder = http
        .request(hop.method.clone(), url.clone())
        .headers(hop.headers.clone());
    if let Some(body) = &hop.body {
        builder = builder.body(body.clone());
    }
    builder.send().await.map_err(classify_send_error)
}

fn advance_redirect(
    client: &EgressHttpClient,
    manifest: &IntegrationProviderManifest,
    configured_host: Option<&str>,
    current: (&Url, redirect::HostPort<'_>),
    reply: (&Response, usize),
    hop_state: &mut redirect::RedirectHopState,
) -> Result<(Url, String, u16), EgressError> {
    let (response, redirects) = reply;
    if redirects >= MAX_REDIRECT_HOPS {
        return Err(EgressError::TooManyRedirects);
    }
    let next_url = redirect::resolve_redirect_url(current.0, response.headers())?;
    let (next_host, next_port) =
        validate_target_url(&next_url, manifest, configured_host, client.pinned_gitea())?;
    let next_hp = redirect::HostPort {
        host: &next_host,
        port: next_port,
    };
    redirect::apply_redirect_hop(current.1, next_hp, response.status(), hop_state);
    Ok((next_url, next_host, next_port))
}

fn record_hop_rate_limit(
    manifest: &IntegrationProviderManifest,
    request: &EgressRequest,
    rate_limiter: &RateLimitScheduler,
    response: &Response,
) -> Option<OffsetDateTime> {
    let rate_meta = ResponseRateHeaders {
        status: response.status().as_u16(),
        headers: response.headers(),
        reset_header_hint: manifest.rate_limit_hints.reset_header.as_deref(),
    };
    rate_limiter.record_response_headers(
        &manifest.id,
        request.scope_key.as_deref(),
        &rate_meta,
        OffsetDateTime::now_utc(),
    )
}

pub(super) fn build_client<R>(resolver: R, ca_pem: Option<&[u8]>) -> Result<Client, EgressError>
where
    R: reqwest::dns::Resolve + 'static,
{
    let mut builder = base_http_client_builder(CONNECT_TIMEOUT)
        .dns_resolver(Arc::new(resolver))
        .https_only(true)
        .read_timeout(READ_TIMEOUT);
    if let Some(pem) = ca_pem {
        let certs = parse_ca_pem_bundle(pem).map_err(|()| EgressError::TlsConfigInvalid)?;
        builder = builder.tls_certs_only(certs);
    }
    builder.build().map_err(|_| EgressError::TlsConfigInvalid)
}

fn classify_send_error(err: reqwest::Error) -> EgressError {
    if let Some(inner) = find_egress_cause(&err) {
        return inner;
    }
    if err.is_timeout() {
        return EgressError::Timeout;
    }
    EgressError::TransportFailed
}

fn find_egress_cause(err: &(dyn std::error::Error + 'static)) -> Option<EgressError> {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(egress) = source.downcast_ref::<EgressError>() {
            return Some(egress.clone());
        }
        current = source.source();
    }
    None
}

pub(super) fn check_attachment_status(
    status: StatusCode,
    filename: &str,
) -> Result<(), SourceError> {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(SourceError::AttachmentAccessDenied {
            filename: filename.to_owned(),
            message: "provider denied attachment download".to_owned(),
        });
    }
    if !status.is_success() {
        return Err(SourceError::ProviderUnreachable {
            status: Some(status.as_u16()),
            message: "attachment download returned non-success status".to_owned(),
        });
    }
    Ok(())
}

pub(super) fn emit_egress_ok(
    operation: EdgeOperationLabel,
    provider_id: &str,
    status: u16,
    started: Instant,
    bytes: u64,
    correlation_id: &str,
) {
    let reason_code = if status >= 400 {
        "upstream_error"
    } else {
        "ok"
    };
    emit_audit_log(&EdgeAuditRecord {
        route: EdgeRouteLabel::Execute,
        operation,
        provider_id: provider_id.to_owned(),
        status,
        duration_ms: started.elapsed().as_millis() as u64,
        bytes,
        reason_code,
        correlation_id: correlation_id.to_owned(),
    });
}

pub(super) fn log_egress_err(
    manifest: &IntegrationProviderManifest,
    correlation_id: &str,
    started: Instant,
    err: &EgressError,
) {
    let status = match err {
        EgressError::HostDisallowed | EgressError::SsrfBlocked | EgressError::NonHttpsScheme => 403,
        EgressError::ResponseTooLarge { .. } => 413,
        EgressError::RateLimited { .. } => 429,
        EgressError::Timeout => 504,
        _ => 502,
    };
    emit_audit_log(&EdgeAuditRecord {
        route: EdgeRouteLabel::Execute,
        operation: EdgeOperationLabel::OutboundHttp,
        provider_id: manifest.id.clone(),
        status,
        duration_ms: started.elapsed().as_millis() as u64,
        bytes: 0,
        reason_code: err.log_reason(),
        correlation_id: correlation_id.to_owned(),
    });
}
