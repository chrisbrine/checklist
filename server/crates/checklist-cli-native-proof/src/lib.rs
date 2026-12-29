//! Shared native provider observation and service proof transport.

pub mod cli;
pub mod descriptor_holders;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod desktop;
#[cfg(target_os = "linux")]
pub mod gate;
#[cfg(target_os = "linux")]
pub mod integration_stdin;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod mount_path;
pub mod procfs;
#[cfg(target_os = "linux")]
pub mod socket_peer;
pub mod staging_proof;
