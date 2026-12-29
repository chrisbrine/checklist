//! Strict §8.4 allowlisted audit log boundary for `checklist-integration-edge`.
pub use checklist_integration_bridge::audit::{
    EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel,
};
pub use checklist_integration_core::edge_helpers::{sanitize_correlation_id, sanitize_provider_id};
use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::MakeWriter, prelude::*};
macro_rules! log_audit {
    ($lvl:ident, $r:expr, $pid:expr, $cid:expr) => {
        tracing::$lvl!(
            target: "checklist_integration_edge::audit",
            route = $r.route.as_str(), operation = $r.operation.as_str(),
            provider_id = $pid, status = $r.status, duration_ms = $r.duration_ms,
            bytes = $r.bytes, reason_code = $r.reason_code, correlation_id = $cid, "edge_event"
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
    log_audit!(warn, r, pid, cid);
}
fn emit_info(r: &EdgeAuditRecord, pid: &str, cid: &str) {
    log_audit!(info, r, pid, cid);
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
