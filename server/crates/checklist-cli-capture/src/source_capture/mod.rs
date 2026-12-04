//! Machine-side source capture. The native broker supplies the 6A workspace
//! binding and rechecks its observation. Selection paths are relative to that root.

#[cfg(target_os = "linux")]
mod git;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod paths;
#[cfg(any(target_os = "linux", test))]
mod registration;
#[cfg(target_os = "linux")]
mod snapshot;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace;

#[cfg(target_os = "linux")]
pub use snapshot::{CapturedSource, stage};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use workspace::BoundWorkspace;

#[cfg(any(target_os = "linux", test))]
pub use registration::{MachineProof, SourceSigner};
