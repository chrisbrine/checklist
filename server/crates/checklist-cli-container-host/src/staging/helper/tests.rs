//! Linux tests of the helper's copy. They run as an ordinary user; as root they skip,
//! because root would pass the permission checks that these tests prove.

use super::*;
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

struct Fixture {
    root: PathBuf,
    workspace: PathBuf,
    user: (u32, u32),
}

impl Fixture {
    /// `None` when the test runs as root.
    fn new() -> Option<Self> {
        let ids = credential_ids();
        if ids[0].0 == 0 || ids[0].1 == 0 {
            eprintln!("skipped: the staging helper tests need an ordinary (non-root) user");
            return None;
        }
        let root = std::env::temp_dir().join(format!("cl-stage-{}", uuid::Uuid::new_v4()));
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        Some(Self {
            root,
            workspace,
            user: ids[0],
        })
    }

    fn stage(&self, path: &str, limit: u64) -> (io::Result<(u64, String)>, Vec<u8>) {
        let request = Request {
            user: self.user,
            path: path.into(),
            limit,
            budget_ms: 5_000,
        };
        let workspace = File::open(&self.workspace).unwrap();
        let mut output = unnamed_output().unwrap();
        let result = capture(&request, credential_ids(), &workspace, &mut output);
        output.rewind().unwrap();
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).unwrap();
        (result, bytes)
    }

    fn refusal(&self, path: &str, limit: u64) -> &'static str {
        let (result, bytes) = self.stage(path, limit);
        assert!(bytes.is_empty(), "{path}: refused copy wrote bytes");
        code(&result.unwrap_err())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn helper_copies_exact_bytes_of_a_regular_workspace_file() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let bytes = b"\x89PNG\r\n\x1a\n\0container\xff";
    fs::create_dir(fixture.workspace.join("art")).unwrap();
    fs::write(fixture.workspace.join("art/icon.png"), bytes).unwrap();
    let (result, copied) = fixture.stage("art/icon.png", 1024);
    let expected = digest::digest(&digest::SHA256, bytes);
    let hex: String = expected
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(result.unwrap(), (bytes.len() as u64, hex));
    assert_eq!(copied, bytes);
}

#[test]
fn helper_refuses_parent_parts_and_symlinks() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fs::write(fixture.root.join("outside.txt"), "outside").unwrap();
    fs::write(fixture.workspace.join("inside.txt"), "inside").unwrap();
    std::os::unix::fs::symlink("../outside.txt", fixture.workspace.join("out")).unwrap();
    std::os::unix::fs::symlink("inside.txt", fixture.workspace.join("in")).unwrap();
    std::os::unix::fs::symlink(&fixture.root, fixture.workspace.join("up")).unwrap();
    for path in [
        "../outside.txt",
        "out",
        "in",
        "up/outside.txt",
        "/etc/passwd/x/..",
    ] {
        assert_eq!(
            fixture.refusal(path, 1024),
            "SOURCE_PATH_OUTSIDE_SCOPE",
            "{path}"
        );
    }
}

#[test]
fn helper_refuses_directories_fifos_hard_links_and_oversize_files() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let workspace = &fixture.workspace;
    fs::create_dir(workspace.join("folder")).unwrap();
    let fifo = std::ffi::CString::new(workspace.join("pipe").to_str().unwrap()).unwrap();
    // SAFETY: the path is NUL-terminated and live for the call.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    fs::write(workspace.join("one.txt"), "one").unwrap();
    fs::hard_link(workspace.join("one.txt"), workspace.join("two.txt")).unwrap();
    fs::write(workspace.join("big.bin"), vec![7_u8; 2048]).unwrap();
    assert_eq!(fixture.refusal("folder", 1024), "FILE_ACCESS_REQUIRED");
    assert_eq!(fixture.refusal("pipe", 1024), "FILE_ACCESS_REQUIRED");
    assert_eq!(fixture.refusal("two.txt", 1024), "FILE_ACCESS_REQUIRED");
    assert_eq!(fixture.refusal("missing", 1024), "FILE_ACCESS_REQUIRED");
    assert_eq!(fixture.refusal("big.bin", 2047), "FILE_TOO_LARGE");
    assert_eq!(fixture.stage("big.bin", 2048).0.unwrap().0, 2048);
}

#[test]
fn helper_reads_only_what_the_user_may_read() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let secret = fixture.workspace.join("secret.txt");
    fs::write(&secret, "secret").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(fixture.refusal("secret.txt", 1024), "FILE_ACCESS_REQUIRED");
    let other = (fixture.user.0 + 1, fixture.user.1);
    let request = Request {
        user: other,
        path: "secret.txt".into(),
        limit: 1024,
        budget_ms: 5_000,
    };
    let workspace = File::open(&fixture.workspace).unwrap();
    let mut output = unnamed_output().unwrap();
    let refused = capture(&request, credential_ids(), &workspace, &mut output).unwrap_err();
    assert_eq!(code(&refused), "FILE_ACCESS_REQUIRED");
    assert_eq!(output.metadata().unwrap().len(), 0);
}

#[test]
fn helper_refuses_a_workspace_descriptor_that_is_not_a_directory() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fs::write(fixture.workspace.join("file"), "x").unwrap();
    let request = Request {
        user: fixture.user,
        path: "file".into(),
        limit: 1024,
        budget_ms: 5_000,
    };
    let not_directory = File::open(fixture.workspace.join("file")).unwrap();
    let mut output = unnamed_output().unwrap();
    let result = capture(&request, credential_ids(), &not_directory, &mut output);
    assert_eq!(code(&result.unwrap_err()), "FILE_ACCESS_REQUIRED");
}

/// Pin `name`, apply `change` to the file, then copy: the copy must see the change.
fn changed_copy(fixture: &Fixture, name: &str, change: impl FnOnce(&PathBuf)) -> String {
    let path = fixture.workspace.join(name);
    fs::write(&path, "same bytes").unwrap();
    let expected = fs::metadata(&path).unwrap();
    let source = File::open(&path).unwrap();
    change(&path);
    let mut output = unnamed_output().unwrap();
    code(&copy(&source, &expected, &mut output, || Ok(())).unwrap_err()).to_owned()
}

#[test]
fn helper_sees_a_mode_link_or_change_time_change_during_the_copy() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let mode =
        |path: &PathBuf| fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(changed_copy(&fixture, "mode.txt", mode), "SOURCE_CHANGED");
    let link = |path: &PathBuf| fs::hard_link(path, path.with_extension("link")).unwrap();
    assert_eq!(changed_copy(&fixture, "link.txt", link), "SOURCE_CHANGED");
    // A rename changes only the change time of the inode (same bytes, size, mode, mtime).
    let ctime = |path: &PathBuf| {
        std::thread::sleep(Duration::from_millis(20));
        fs::rename(path, path.with_extension("moved")).unwrap();
    };
    assert_eq!(changed_copy(&fixture, "ctime.txt", ctime), "SOURCE_CHANGED");
}

#[test]
fn root_waits_a_bounded_time_and_reaps_a_helper_that_does_not_end() {
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let refused = wait(&mut child, Duration::from_millis(200)).unwrap_err();
    assert_eq!(code(&refused), "SOURCE_CAPTURE_TIMEOUT");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(child.try_wait().unwrap().is_some(), "the helper is reaped");
    let mut quick = Command::new("true").spawn().unwrap();
    assert!(wait(&mut quick, Duration::from_secs(5)).unwrap().success());
}
