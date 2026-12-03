mod source_capture;

#[cfg(target_os = "linux")]
pub use source_capture::{BoundWorkspace, CapturedSource, stage};

#[cfg(any(target_os = "linux", test))]
pub use source_capture::{MachineProof, SourceSigner};
