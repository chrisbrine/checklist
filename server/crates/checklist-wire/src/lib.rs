//! Portable wire JSON admission, MCP catalog contracts and browser types.

pub mod acceptance;
pub mod browser_media;
pub mod browser_write;
pub mod catalog_contract;
mod catalog_gates;
mod catalog_sets;
pub use checklist_council as council;
pub use checklist_wire_communication::{
    delivery_timeline, expected_response, inbox_projection, message_semantics, wake_context,
};
pub use checklist_wire_reads::{browser_selector, json_input, protocol};
pub mod error_recovery;
pub mod evidence_wire;
pub mod source_capture;
