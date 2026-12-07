//! Codex provider observations and desktop delivery.

#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
#[path = "providers/codex_desktop/mod.rs"]
pub mod desktop_providers;
#[cfg(target_os = "macos")]
#[path = "providers/codex_cli/mac_exec.rs"]
pub mod mac_exec;
#[cfg(any(target_os = "linux", test))]
#[path = "providers/codex_cli/observation.rs"]
pub mod observation;
