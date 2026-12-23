//! Portable wire JSON admission, MCP catalog contracts and browser types.

pub mod acceptance;
pub mod browser_media;
pub mod browser_selector;
pub mod browser_write;
pub mod catalog_contract;
mod catalog_gates;
mod catalog_sets;
pub use checklist_council as council;
pub mod delivery_timeline;
pub mod error_recovery;
pub mod evidence_wire;
pub mod expected_response;
pub mod inbox_projection;
pub mod json_input;
pub mod message_semantics;
pub mod protocol;
pub mod wake_context;
