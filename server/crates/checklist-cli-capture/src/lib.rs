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
    CaptureSelection, CapturedSource, is_broker_attachment, mark_broker_attachment,
    probe_host_git, stage, stage_into,
};

#[cfg(any(target_os = "linux", test))]
pub use source_capture::{MachineProof, SourceSigner};

#[cfg(all(test, target_os = "linux"))]
fn fixture_folders() -> (std::path::PathBuf, std::path::PathBuf) {
    let temp = std::env::temp_dir();
    let managed = temp.starts_with("/workspaces")
        && temp
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b".fleet-task-v2-"));
    let parent = std::env::var_os("CHECKLIST_6D_SCRATCH")
        .map(std::path::PathBuf::from)
        .or_else(|| managed.then_some(temp));
    let (parent, name) = match parent {
        Some(path) => (path.canonicalize().unwrap(), "trash"),
        None => (
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap()),
            ".Trash",
        ),
    };
    let trash = parent.join(name);
    std::fs::create_dir_all(&trash).unwrap();
    (parent, trash)
}
