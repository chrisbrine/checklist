//! `checklist mcp --container`: hand stdin and stdout to the host and wait.
//!
//! The host answers with one JSON line and closes the socket when the channel ends.
//! A socket that closes with no reply means that the host went away: the shim connects
//! again with the same stdin and stdout (see `reconnect`).
//! The shim never serves MCP itself and never holds a credential.

#[cfg(unix)]
mod reconnect;
#[cfg(target_os = "linux")]
pub(crate) use unix::answer_with_pin;
#[cfg(unix)]
pub use unix::{Reply, answer, run, wait};
#[cfg(unix)]
use unix::{connect, exchange};

/// The host socket as the containers see it.
pub const SOCKET: &str = "/shared/run/checklist-host.sock";
/// The read-only CLI host socket as the containers see it.
pub const READ_ONLY_SOCKET: &str = "/shared/run/checklist-host-ro.sock";
/// The integration-stdin broker socket as the containers see it.
pub const INTEGRATION_SOCKET: &str = "/shared/run/checklist-host-integration.sock";

#[cfg(not(unix))]
#[derive(Debug, PartialEq, Eq)]
pub enum Reply { Admitted, Refused(String), Upgrade(String) }

#[cfg(not(unix))]
pub fn run(_socket: &std::path::Path) -> std::io::Result<Reply> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Checklist container host (`mcp --container`) requires Linux"))
}

#[cfg(unix)]
mod unix;
