//! Nalgrove container host: admit an MCP shim from a named Fleet container.
//!
//! The root host service reads the shim's kernel identity from the host `/proc`,
//! checks that its parent is a configured Claude Code or Codex provider in the same
//! container, checks the stdio pipe holders and finds the provider's conversation ID.
//! One container is one trust domain (owner decision, 8 Dec 2026).

pub mod admission;
#[cfg(target_os = "linux")]
mod broker;
pub mod config;
#[cfg(target_os = "linux")]
pub use checklist_cli_capture::file_scopes::contained;
pub mod container;
pub mod conversation;
#[cfg(target_os = "linux")]
mod gate;
#[cfg(target_os = "linux")]
mod journal;
#[cfg(target_os = "linux")]
mod machine;
pub use checklist_cli_host::{passing, stdio};
pub use checklist_cli_native_proof::procfs;
#[cfg(target_os = "linux")]
mod relay;
#[cfg(target_os = "linux")]
pub mod service;
pub mod shim;
#[cfg(any(target_os = "linux", test))]
pub mod staging;

pub use checklist_cli_container_relay::Refusal;
pub(crate) use checklist_cli_container_relay::unavailable;
