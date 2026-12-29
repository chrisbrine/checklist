//! Machine-side source capture; selection paths are relative to the bound root.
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
#[cfg(any(target_os = "linux", test))]
pub use registration::{MachineProof, SourceSigner};
#[cfg(target_os = "linux")]
pub use snapshot::{CaptureSelection, CapturedSource, stage, stage_into};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use workspace::BoundWorkspace;
#[cfg(target_os = "linux")]
pub fn probe_host_git() -> std::io::Result<()> {
    static C: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let g = || C.lock().unwrap_or_else(|e| e.into_inner());
    let hit = g().filter(|t| t.elapsed().as_secs() < 60);
    hit.map_or_else(
        || git::Git::host().map(|_| *g() = Some(std::time::Instant::now())),
        |_| Ok(()),
    )
}
#[cfg(all(test, target_os = "linux"))]
mod probe_tests {
    #[test]
    fn host_git_probe_caches_success() {
        super::probe_host_git().unwrap();
        super::probe_host_git().unwrap();
    }
}
