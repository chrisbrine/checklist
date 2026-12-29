//! Linux tests of the root side's workspace pin. The test process stands in for the
//! provider: its root is `/`, so the workspace is a host path.

use super::*;
use crate::machine::tests::signing::issuer;
use std::fs;

mod root;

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
    let (state, _) = issuer();
    let store = Arc::new(state.open());
    // SAFETY: getuid and getgid have no preconditions.
    let user = unsafe { (libc::getuid(), libc::getgid()) };
    let stager = Stager::new(
        PathBuf::from("/proc"),
        own(),
        "none",
        (&path, pinned),
        user,
        store,
    )
    .unwrap();
    Some((stager, root))
}

#[test]
fn the_pinned_workspace_must_belong_to_the_provider() {
    let root = File::open(std::env::temp_dir()).unwrap();
    let owner = root.metadata().unwrap().uid();
    assert!(check_owner(&root, owner).is_ok());
    let refusal = check_owner(&root, owner ^ 1).unwrap_err();
    assert_eq!(refusal.to_string(), "SOURCE_PATH_OUTSIDE_SCOPE");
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

#[test]
fn staging_refuses_a_changed_provider_group_before_opening_the_workspace() {
    let _guard = helper::SOURCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("cl-stager-ids-{}", Uuid::new_v4()));
    let (pid, stat) = own();
    let provider = root.join(pid.to_string());
    fs::create_dir_all(&provider).unwrap();
    fs::copy(format!("/proc/{pid}/stat"), provider.join("stat")).unwrap();
    let status = provider.join("status");
    let write_group = |real, effective| {
        fs::write(
            &status,
            format!("Uid: 1000 1000 1000 1000\nGid: {real} {effective} 1000 1000\n"),
        )
        .unwrap();
    };
    write_group(1000, 1000);
    let (state, _) = issuer();
    let stager = Stager::new(
        root.clone(),
        (pid, stat),
        "none",
        ("/missing", (0, 0)),
        (1000, 1000),
        Arc::new(state.open()),
    )
    .unwrap();
    for (real, effective) in [(1001, 1000), (1000, 1001)] {
        write_group(real, effective);
        let deadline = Instant::now();
        let file = stager.stage_file("a.txt", 1024, deadline).unwrap_err();
        assert_eq!(file.to_string(), "FILE_ACCESS_REQUIRED");
        assert_eq!(
            stager.stage(&[], deadline).unwrap_err().to_string(),
            "FILE_ACCESS_REQUIRED"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stager_stage_scoped_reports_scope_metadata_limit_for_over_64kib_include_paths() {
    use checklist_cli_capture::evidence_ops::extract_limit_details;
    let _guard = helper::SOURCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((stager, root)) = stager(|seen| (seen.dev(), seen.ino())) else { return };
    let big: Vec<String> = (0..650).map(|i| format!("Assets/Scripts/Module_{i:04}/{}", "p".repeat(80))).collect();
    let err = stager.stage_scoped(&big, &[], Instant::now()).expect_err("oversize scope metadata");
    let details = extract_limit_details(&err).expect("structured details");
    assert_eq!((err.to_string().as_str(), details.dimension.as_str(), details.limit), ("SOURCE_LIMIT_EXCEEDED", "scope_metadata_bytes", 24_576));
    assert!(details.measured > 65_536 && details.next_action.contains("include_paths"));
    fs::remove_dir_all(root).unwrap();
}
