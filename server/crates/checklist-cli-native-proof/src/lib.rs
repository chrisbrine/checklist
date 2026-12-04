//! Shared native provider observation and service proof transport.

pub mod cli;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
pub mod desktop;
#[cfg(target_os = "macos")]
pub mod macos;
