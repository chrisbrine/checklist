//! Strict §8.4 allowlisted audit log boundary for `checklist-integration-edge`.

use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::MakeWriter, prelude::*};

/// Fixed allowlisted HTTP route labels (§8.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeRouteLabel {
    Health,
    HealthLive,
    HealthReady,
    StageCredential,
    ConsumeHandle,
    Execute,
    Unknown,
}

impl EdgeRouteLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Health => "internal_health",
            Self::HealthLive => "health_live",
            Self::HealthReady => "health_ready",
            Self::StageCredential => "stage_credential",
            Self::ConsumeHandle => "consume_handle",
            Self::Execute => "execute",
            Self::Unknown => "unknown_route",
        }
    }
}

/// Fixed allowlisted operation labels (§8.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeOperationLabel {
    None,
    StageToken,
    StageAppFlowCode,
    ConsumeHandle,
    ValidateCredential,
    ListScopes,
    ListChangedItems,
    FetchItemFull,
    DownloadAttachment,
    ApplyAction,
    OutboundHttp,
    VaultResolve,
}

impl EdgeOperationLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StageToken => "stage_token",
            Self::StageAppFlowCode => "stage_app_flow_code",
            Self::ConsumeHandle => "consume_handle",
            Self::ValidateCredential => "validate_credential",
            Self::ListScopes => "list_scopes",
            Self::ListChangedItems => "list_changed_items",
            Self::FetchItemFull => "fetch_item_full",
            Self::DownloadAttachment => "download_attachment",
            Self::ApplyAction => "apply_action",
            Self::OutboundHttp => "outbound_http",
            Self::VaultResolve => "vault_resolve",
        }
    }
}

/// Sanitized structured audit record containing ONLY §8.4 allowlisted fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EdgeAuditRecord {
    pub route: EdgeRouteLabel,
    pub operation: EdgeOperationLabel,
    pub provider_id: String,
    pub status: u16,
    pub duration_ms: u64,
    pub bytes: u64,
    pub reason_code: &'static str,
    pub correlation_id: String,
}

macro_rules! log_audit_event {
    ($level:ident, $r:expr, $pid:expr, $cid:expr) => {
        tracing::$level!(
            target: "checklist_integration_edge::audit",
            route = $r.route.as_str(),
            operation = $r.operation.as_str(),
            provider_id = $pid,
            status = $r.status,
            duration_ms = $r.duration_ms,
            bytes = $r.bytes,
            reason_code = $r.reason_code,
            correlation_id = $cid,
            "edge_event"
        )
    };
}

/// Emit one strictly allowlisted §8.4 audit event.
pub fn emit_audit_log(r: &EdgeAuditRecord) {
    let (pid, cid) = (
        sanitize_provider_id(&r.provider_id),
        sanitize_correlation_id(&r.correlation_id),
    );
    if r.status >= 400 {
        emit_warn(r, pid, cid);
    } else {
        emit_info(r, pid, cid);
    }
}

fn emit_warn(r: &EdgeAuditRecord, pid: &str, cid: &str) {
    log_audit_event!(warn, r, pid, cid);
}

fn emit_info(r: &EdgeAuditRecord, pid: &str, cid: &str) {
    log_audit_event!(info, r, pid, cid);
}

/// Sanitize a provider ID so untrusted/secret-bearing strings never reach logs.
pub fn sanitize_provider_id(raw: &str) -> &str {
    if raw.is_empty() || raw == "none" {
        return "none";
    }
    let ok = raw.len() <= 64
        && raw
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if ok { raw } else { "invalid" }
}

/// Sanitize a correlation ID to a bounded safe ASCII token (never secrets or URLs).
pub fn sanitize_correlation_id(raw: &str) -> &str {
    if raw.is_empty() {
        return "none";
    }
    let ok = raw.len() <= 64
        && !checklist_integration_core::contains_raw_credential(raw)
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if ok { raw } else { "invalid" }
}

pub fn build_subscriber<W>(writer: W, filter: EnvFilter) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(filter_fn(|m| {
            m.target().starts_with("checklist_integration_edge::")
        }))
        .with(filter)
        .with(tracing_subscriber::fmt::layer().json().with_writer(writer))
}

pub fn init_subscriber() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    build_subscriber(std::io::stdout, filter).init();
}
