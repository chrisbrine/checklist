//! Shared native provider observation and service proof transport.

pub mod cli;
pub mod descriptor_holders;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
pub mod desktop;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "linux")]
pub mod socket_peer;
