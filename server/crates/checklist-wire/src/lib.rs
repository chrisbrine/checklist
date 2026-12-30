//! Portable wire JSON admission, MCP catalog contracts and browser types.

pub mod acceptance;
pub mod agent_actions;
pub mod browser_media;
pub mod browser_write;
pub mod catalog_contract;
mod catalog_gates;
mod catalog_sets;
pub use checklist_wire_communication::{
    answer_content, delivery_timeline, designation_form, expected_response, inbox_generation_guard,
    inbox_projection, inbox_query, message_semantics, request_inspection, rich_content_css,
    semantics_validation, wake_context,
};
pub use checklist_wire_reads::{browser_selector, json_input, protocol};
#[cfg(not(target_arch = "wasm32"))]
pub use checklist_wire_reads::{gateway_metrics, metrics};
pub mod error_recovery;
pub mod evidence_wire;
pub mod mcp_recovery_targets;
pub mod my_work_cursor;
pub mod review_findings;
pub mod review_wire;
pub mod source_capture;
