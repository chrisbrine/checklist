//! Codex provider observations and desktop delivery.

#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
#[path = "providers/codex_desktop/mod.rs"]
pub mod desktop_providers;
#[cfg(any(target_os = "linux", test))]
#[path = "providers/codex_cli/observation.rs"]
pub mod observation;
