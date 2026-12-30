//! Checklist domain rules and types.

pub use checklist_wire::{
    acceptance, agent_actions, browser_media, browser_selector, browser_write, error_recovery,
    evidence_wire, json_input, my_work_cursor, protocol, review_findings, source_capture,
};
#[cfg(feature = "native")]
pub use checklist_wire::{gateway_metrics, metrics};
#[cfg(feature = "native")]
pub mod catalog_rules;
pub mod mcp_result_format;
/// Maximum byte range length for managed object reads (8 MiB).
pub const MAX_RANGE_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(feature = "native")]
pub mod identity;
#[cfg(feature = "native")]
pub mod owner_settings_slice;

#[cfg(feature = "native")]
mod revision {
    /// The initial revision of a newly created record.
    pub(crate) const INITIAL: u64 = 1;
}

#[cfg(all(test, feature = "native"))]
mod tests {
    #[test]
    fn revisions_start_at_one() {
        assert_eq!(super::revision::INITIAL, 1);
    }
}

#[cfg(feature = "native")]
pub mod activity;
#[cfg(feature = "native")]
pub mod authority;
#[cfg(feature = "native")]
pub mod backup_records;
#[cfg(feature = "native")]
pub mod communication;
#[cfg(feature = "native")]
pub mod media_authoring;
#[cfg(feature = "native")]
pub mod media_decisions;
#[cfg(feature = "native")]
pub mod media_intake;
#[cfg(feature = "native")]
pub mod project_transfer;
#[cfg(feature = "native")]
pub mod projects;
#[cfg(feature = "native")]
pub mod retention_records;
#[cfg(feature = "native")]
pub mod review;
#[cfg(feature = "native")]
pub mod source_instructions;
#[cfg(feature = "native")]
pub mod tickets;
#[cfg(feature = "native")]
pub mod triages;

/// True when `path` is a clean workspace-relative external-reference path.
pub fn clean_external_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.starts_with('/')
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
}

/// Baseline server-side `evidence_workspace` summary before local host decoration (CL-325).
pub fn evidence_workspace_baseline(task_id: &str, attempt_id: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "status": "host_required", "task_id": task_id, "attempt_id": attempt_id,
        "evidence_dir": null, "scratch_dir": null, "outside_tracked_sources": true,
        "managed_text_route": {"tool": "attachment_add", "source_kind": "report_text", "max_bytes": 65536},
        "managed_upload_limit_bytes": 524_288_000_u64, "external_reference_supported": false,
        "retirement_policy": "trash_only_after_verified_upload", "auto_delete_on_session_end": false,
        "capability_limit": "No local host evidence directory is attached on this channel; use attachment_add with source.kind=\"report_text\" for UTF-8 reports up to 65,536 bytes."
    })
}
