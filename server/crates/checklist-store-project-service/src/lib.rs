//! Transactional project and Triage services.

pub mod projects;
pub mod triages;

// The browser contract is shared with the dependency-minimal Wasm client.
pub use checklist_domain::protocol as browser_protocol;
