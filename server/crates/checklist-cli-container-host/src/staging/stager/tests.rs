//! Linux tests of the root side's workspace pin. The test process stands in for the
//! provider: its root is `/`, so the workspace is a host path.

use super::*;
use std::fs;

fn own() -> (i32, Stat) {
    let pid = i32::try_from(std::process::id()).unwrap();
    (
        pid,
        Process::new(&PathBuf::from("/proc"), pid).stat().unwrap(),
    )
}

/// A stager for a new temporary workspace, or `None` as root (the stager refuses root).
fn stager(identity: impl FnOnce(&fs::Metadata) -> (u64, u64)) -> Option<(Stager, PathBuf)> {
    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } == 0 {
        eprintln!("skipped: the stager refuses a root provider");
        return None;
    }
    let root = std::env::temp_dir().join(format!("cl-stager-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("workspace")).unwrap();
    let pinned = identity(&fs::metadata(root.join("workspace")).unwrap());
    let path = root.join("workspace").to_str().unwrap().to_owned();
    let stager = Stager::new(PathBuf::from("/proc"), own(), (&path, pinned)).unwrap();
    Some((stager, root))
}

#[test]
fn stager_opens_the_admitted_workspace() {
    let Some((stager, root)) = stager(|seen| (seen.dev(), seen.ino())) else {
        return;
    };
    let opened = File::from(stager.open_workspace().unwrap());
    assert!(opened.metadata().unwrap().is_dir());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stager_refuses_a_workspace_with_another_device_or_inode() {
    for change in [(0, 1), (1, 0)] {
        let Some((stager, root)) = stager(|seen| (seen.dev() ^ change.0, seen.ino() ^ change.1))
        else {
            return;
        };
        let refusal = stager.open_workspace().unwrap_err();
        assert_eq!(refusal.to_string(), "ROOT_MISMATCH");
        let staged = stager
            .stage_file("a.txt", 1024, Instant::now())
            .unwrap_err();
        assert_eq!(staged.to_string(), "ROOT_MISMATCH");
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn stager_refuses_a_workspace_replaced_after_admission() {
    let Some((stager, root)) = stager(|seen| (seen.dev(), seen.ino())) else {
        return;
    };
    // The old directory stays, so the new one cannot reuse its inode.
    fs::rename(root.join("workspace"), root.join("old")).unwrap();
    fs::create_dir(root.join("workspace")).unwrap();
    assert_eq!(
        stager.open_workspace().unwrap_err().to_string(),
        "ROOT_MISMATCH"
    );
    fs::remove_dir_all(root).unwrap();
}
