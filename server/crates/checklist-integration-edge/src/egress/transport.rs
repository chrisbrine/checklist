//! Egress redirect loop, HTTP client construction, error classification and audit logging.
use std::{sync::Arc, time::Instant};

use checklist_integration_core::{IntegrationProviderManifest, SourceError};
use reqwest::{Client, Response, StatusCode, Url, header::AUTHORIZATION};
use time::OffsetDateTime;

use super::{
    CONNECT_TIMEOUT, EgressHttpClient, EgressRequest, MAX_REDIRECT_HOPS, READ_TIMEOUT,
    REQUEST_TIMEOUT, redirect, validate_target_url,
};
use crate::client::{base_http_client_builder, parse_ca_pem_bundle};
use crate::logging::{
    EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, emit_audit_log, sanitize_correlation_id,
};
use crate::metrics::{EdgeMetrics, EgressErrorReason};
use crate::{error::EgressError, rate_limit::RateLimitScheduler, rate_limit::ResponseRateHeaders};
use checklist_domain::metrics::ProviderLabel;

pub(super) fn outbound_span(provider_id: &str, correlation_id: &str) -> tracing::Span {
    tracing::info_span!(
        target: "checklist_integration_edge::egress",
        "outbound_http",
        provider = ProviderLabel::from_id(provider_id).as_str(),
        correlation_id = sanitize_correlation_id(correlation_id),
    )
}

pub(super) struct RedirectOutcome {
    pub(super) resp: Response,
    pub(super) final_host: String,
    pub(super) redirects_followed: usize,
    pub(super) sent_auth_on_final_hop: bool,
}

pub(super) async fn run_redirect_chain(
    client: &EgressHttpClient,
    manifest: &IntegrationProviderManifest,
    req: &EgressRequest,
    rl: &RateLimitScheduler,
) -> Result<RedirectOutcome, EgressError> {
    let cfg_host = req.configured_host.as_deref();
    let mut url = Url::parse(&req.url).map_err(|_| EgressError::InvalidUrl)?;
    let (mut host, mut port) =
        validate_target_url(&url, manifest, cfg_host, client.pinned_gitea())?;
    let mut hop = redirect::RedirectHopState {
        method: req.method.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    let mut hops = 0usize;
    loop {
        let resp = send_single_hop(client, &manifest.id, &url, (&host, port), &hop).await?;
        let status = resp.status();
        let retry_after_at = record_hop_rate_limit(manifest, req, rl, &resp);
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(EgressError::RateLimited { retry_after_at });
        }
        let sent_auth_on_final_hop = hop.headers.contains_key(AUTHORIZATION);
        if !redirect::is_redirect_status(status) {
            return Ok(RedirectOutcome {
                resp,
                final_host: host,
                redirects_followed: hops,
                sent_auth_on_final_hop,
            });
        }
        if req.reject_redirects {
            return Err(EgressError::InvalidRedirect);
        }
        if req.pass_through_redirects {
            return Ok(RedirectOutcome {
                resp,
                final_host: host,
                redirects_followed: hops,
                sent_auth_on_final_hop,
            });
        }
        let cur = redirect::HostPort { host: &host, port };
        (url, host, port) = advance_redirect(
            client,
            manifest,
            cfg_host,
            (&url, cur),
            (&resp, hops),
            &mut hop,
        )?;
        hops += 1;
    }
}
async fn send_single_hop(
    client: &EgressHttpClient,
    pid: &str,
    url: &Url,
    target: (&str, u16),
    hop: &redirect::RedirectHopState,
) -> Result<Response, EgressError> {
    let mut b = client
        .select_client(pid, target.0, target.1)
        .request(hop.method.clone(), url.clone())
        .headers(hop.headers.clone());
    if let Some(body) = &hop.body {
        b = b.body(body.clone());
    }
    b.send().await.map_err(classify_send_error)
}
fn advance_redirect(
    client: &EgressHttpClient,
    manifest: &IntegrationProviderManifest,
    cfg_host: Option<&str>,
    cur: (&Url, redirect::HostPort<'_>),
    reply: (&Response, usize),
    hop: &mut redirect::RedirectHopState,
) -> Result<(Url, String, u16), EgressError> {
    if reply.1 >= MAX_REDIRECT_HOPS {
        return Err(EgressError::TooManyRedirects);
    }
    let next_url = redirect::resolve_redirect_url(cur.0, reply.0.headers())?;
    let (host, port) = validate_target_url(&next_url, manifest, cfg_host, client.pinned_gitea())?;
    let next = redirect::HostPort { host: &host, port };
    redirect::apply_redirect_hop(cur.1, next, reply.0.status(), hop);
    Ok((next_url, host, port))
}
fn record_hop_rate_limit(
    m: &IntegrationProviderManifest,
    req: &EgressRequest,
    rl: &RateLimitScheduler,
    resp: &Response,
) -> Option<OffsetDateTime> {
    let meta = ResponseRateHeaders {
        status: resp.status().as_u16(),
        headers: resp.headers(),
        reset_header_hint: m.rate_limit_hints.reset_header.as_deref(),
    };
    let now = OffsetDateTime::now_utc();
    rl.record_response_headers(&m.id, req.scope_key.as_deref(), &meta, now)
}
pub(super) fn build_client<R: reqwest::dns::Resolve + 'static>(
    resolver: R,
    ca_pem: Option<&[u8]>,
) -> Result<Client, EgressError> {
    let mut b = base_http_client_builder(CONNECT_TIMEOUT)
        .dns_resolver(Arc::new(resolver))
        .https_only(true)
        .read_timeout(READ_TIMEOUT)
        .timeout(REQUEST_TIMEOUT);
    if let Some(pem) = ca_pem {
        let certs = parse_ca_pem_bundle(pem).ok_or(EgressError::TlsConfigInvalid)?;
        b = b.tls_certs_only(certs);
    }
    b.build().map_err(|_| EgressError::TlsConfigInvalid)
}
fn classify_send_error(err: reqwest::Error) -> EgressError {
    if let Some(inner) = find_egress_cause(&err) {
        return inner;
    }
    if err.is_timeout() {
        EgressError::Timeout
    } else {
        EgressError::TransportFailed
    }
}
fn find_egress_cause(err: &(dyn std::error::Error + 'static)) -> Option<EgressError> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(src) = cur {
        if let Some(egress) = src.downcast_ref::<EgressError>() {
            return Some(egress.clone());
        }
        cur = src.source();
    }
    None
}
pub(super) fn check_attachment_status(
    status: StatusCode,
    filename: &str,
    sent_auth_on_final_hop: bool,
) -> Result<(), SourceError> {
    if status == StatusCode::UNAUTHORIZED && sent_auth_on_final_hop {
        return Err(SourceError::CredentialRejected {
            message: "provider rejected credential during attachment download".to_owned(),
        });
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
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
    metrics: &EdgeMetrics,
    op: EdgeOperationLabel,
    pid: &str,
    outcome: (u16, u64),
    timing: (Instant, &str),
) {
    metrics.record_outbound_ok(pid, outcome.0, timing.0.elapsed());
    let reason = if outcome.0 >= 400 {
        "upstream_error"
    } else {
        "ok"
    };
    emit_egress_record(op, pid, (outcome.0, outcome.1, reason), timing);
}
pub(super) fn log_egress_err(
    metrics: &EdgeMetrics,
    m: &IntegrationProviderManifest,
    cid: &str,
    started: Instant,
    err: &EgressError,
) {
    let (st, reason) = match err {
        EgressError::HostDisallowed | EgressError::NonHttpsScheme => {
            (403, EgressErrorReason::HostDisallowed)
        }
        EgressError::SsrfBlocked => (403, EgressErrorReason::SsrfBlocked),
        EgressError::ResponseTooLarge { .. } => (413, EgressErrorReason::ResponseTooLarge),
        EgressError::RateLimited { .. } => (429, EgressErrorReason::RateLimited),
        EgressError::Timeout => (504, EgressErrorReason::Timeout),
        EgressError::TransportFailed => (502, EgressErrorReason::Transport),
        _ => (502, EgressErrorReason::Other),
    };
    metrics.record_outbound_err(&m.id, reason, started.elapsed());
    emit_egress_record(
        EdgeOperationLabel::OutboundHttp,
        &m.id,
        (st, 0, err.log_reason()),
        (started, cid),
    );
}
fn emit_egress_record(
    operation: EdgeOperationLabel,
    provider_id: &str,
    outcome: (u16, u64, &'static str),
    timing: (Instant, &str),
) {
    emit_audit_log(&EdgeAuditRecord {
        route: EdgeRouteLabel::Execute,
        operation,
        provider_id: provider_id.to_owned(),
        status: outcome.0,
        duration_ms: timing.0.elapsed().as_millis() as u64,
        bytes: outcome.1,
        reason_code: outcome.2,
        correlation_id: timing.1.to_owned(),
    });
}
