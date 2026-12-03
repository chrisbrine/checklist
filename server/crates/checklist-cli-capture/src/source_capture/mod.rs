//! Machine-side source capture. The native broker supplies the 6A workspace
//! binding and rechecks its observation. Selection paths are relative to that root.

#[cfg(target_os = "linux")]
mod git;
#[cfg(target_os = "linux")]
mod paths;
#[cfg(any(target_os = "linux", test))]
mod registration;
#[cfg(target_os = "linux")]
mod snapshot;

#[cfg(target_os = "linux")]
pub use snapshot::{BoundWorkspace, CapturedSource, stage};

#[cfg(any(target_os = "linux", test))]
pub use registration::{MachineProof, SourceSigner};
