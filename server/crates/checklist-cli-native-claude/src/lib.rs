//! Claude provider CLI observations and desktop peer delivery.

#[path = "providers/claude_cli/mod.rs"]
pub mod cli;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
#[path = "providers/claude_desktop/mod.rs"]
pub mod desktop;
