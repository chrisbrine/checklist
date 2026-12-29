//! Machine-side source capture; selection paths are relative to the bound root.
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod git;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod paths;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod provenance;
#[cfg(any(target_os = "linux", target_os = "windows", test))]
mod registration;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod snapshot;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod workspace;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use provenance::{is_broker_attachment, mark_broker_attachment};
#[cfg(any(target_os = "linux", target_os = "windows", test))]
pub use registration::{MachineProof, SourceSigner};
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use snapshot::{CaptureSelection, CapturedSource, stage, stage_into};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use workspace::BoundWorkspace;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub fn probe_host_git() -> std::io::Result<()> {
    static C: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let g = || C.lock().unwrap_or_else(|e| e.into_inner());
    let hit = g().filter(|t| t.elapsed().as_secs() < 60);
    hit.map_or_else(
        || git::Git::host().map(|_| *g() = Some(std::time::Instant::now())),
        |_| Ok(()),
    )
}
#[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
mod probe_tests {
    #[test]
    fn host_git_probe_caches_success() {
        super::probe_host_git().unwrap();
        super::probe_host_git().unwrap();
    }
}
