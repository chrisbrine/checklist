//! Machine-side source capture. The native broker supplies the 6A workspace
//! binding and rechecks its observation. Selection paths are relative to that root.

#[cfg(target_os = "linux")]
mod git;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod paths;
#[cfg(target_os = "linux")]
mod provenance;
#[cfg(any(target_os = "linux", test))]
mod registration;
#[cfg(target_os = "linux")]
mod snapshot;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace;

#[cfg(target_os = "linux")]
pub use provenance::{is_broker_attachment, mark_broker_attachment};
#[cfg(target_os = "linux")]
pub use snapshot::{CaptureSelection, CapturedSource, stage, stage_into};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use workspace::BoundWorkspace;

/// Check the container capture's Landlock ABI and pin its trusted host Git.
#[cfg(target_os = "linux")]
pub fn probe_host_git() -> std::io::Result<()> {
    git::Git::host().map(|_| ())
}

#[cfg(any(target_os = "linux", test))]
pub use registration::{MachineProof, SourceSigner};
