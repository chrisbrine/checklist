#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod evidence_ops;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod evidence_workspace;
#[cfg(target_os = "linux")]
pub mod file_scopes;
mod source_capture;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use source_capture::BoundWorkspace;
#[cfg(target_os = "linux")]
pub use source_capture::{
    CapturedSource, is_broker_attachment, mark_broker_attachment, probe_host_git, stage, stage_into,
};

#[cfg(any(target_os = "linux", test))]
pub use source_capture::{MachineProof, SourceSigner};
