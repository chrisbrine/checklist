//! IP-range SSRF guard and host allowlist validation (§8.2).
pub(super) use checklist_integration_bridge::ip_guard::is_pinned_gitea_target;
pub use checklist_integration_bridge::ip_guard::{
    is_disallowed_ip, validate_resolved_ip, validate_target_url,
};
