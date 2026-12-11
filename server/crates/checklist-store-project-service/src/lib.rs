//! Transactional project and Triage services.

pub mod projects;
pub mod triages;

// The browser contract is shared with the dependency-minimal Wasm client.
#[path = "../../checklist-web-core/src/protocol/mod.rs"]
pub mod browser_protocol;
