use super::*;
use crate::source_capture::provenance::mark_broker_attachment;
use checklist_client::commands::mcp::channel::WORKSPACE_ATTACHMENT_PREFIX;
use uuid::Uuid;

fn write_broker_file(fixture: &Fixture, bytes: &[u8]) -> String {
    let id = Uuid::new_v4();
    let name = format!("{WORKSPACE_ATTACHMENT_PREFIX}{}", id.hyphenated());
    let path = fixture.repo.join(&name);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.sync_data().unwrap();
    mark_broker_attachment(&file, id).unwrap();
    name
}

fn write_user_attachment_file(fixture: &Fixture, bytes: &[u8]) -> String {
    let name = format!(
        "{WORKSPACE_ATTACHMENT_PREFIX}{}",
        Uuid::new_v4().hyphenated()
    );
    fixture.put(&name, bytes);
    name
}

fn capture_catalog(workspace: &BoundWorkspace, additional: &[String]) -> Value {
    let mut bytes = Vec::new();
    capture(
        workspace,
        CaptureSelection {
            include_paths: &[],
            additional_paths: additional,
        },
        &mut bytes,
        || Ok(()),
        Git::select,
    )
    .unwrap();
    catalog(&bytes).1
}

fn assert_filtered(ws: &BoundWorkspace, broker: &str, user: &str, b_data: &[u8], u_data: &[u8]) {
    let automatic = capture_catalog(ws, &[]);
    assert!(automatic["files"].get(broker).is_none());
    assert_eq!(automatic["files"][user]["sha256"], sha(u_data));
    let explicit = capture_catalog(ws, &[broker.to_owned()]);
    assert_eq!(explicit["files"][broker]["sha256"], sha(b_data));
}

#[test]
fn untracked_capture_skips_only_broker_written_attachments_unless_explicit() {
    let fixture = Fixture::new();
    fixture.setup();
    let broker = write_broker_file(&fixture, b"broker review archive");
    let user = write_user_attachment_file(&fixture, b"real user untracked file");
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    assert_filtered(
        &workspace,
        &broker,
        &user,
        b"broker review archive",
        b"real user untracked file",
    );
}

#[test]
fn index_capture_skips_broker_file_and_keeps_user_file_with_same_name_pattern() {
    let fixture = Fixture::new();
    fixture.setup();
    let broker = write_broker_file(&fixture, b"staged broker bytes");
    let user = write_user_attachment_file(&fixture, b"staged real user bytes");
    fixture.git(&["add", &broker, &user]);
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    assert_filtered(
        &workspace,
        &broker,
        &user,
        b"staged broker bytes",
        b"staged real user bytes",
    );
}

#[test]
fn committed_tree_capture_skips_broker_file_and_keeps_user_file() {
    let fixture = Fixture::new();
    fixture.setup();
    let broker = write_broker_file(&fixture, b"committed broker bytes");
    let user = write_user_attachment_file(&fixture, b"committed real user bytes");
    fixture.git(&["add", &broker, &user]);
    fixture.git(&["commit", "-qm", "add attachment-named files"]);
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    assert_filtered(
        &workspace,
        &broker,
        &user,
        b"committed broker bytes",
        b"committed real user bytes",
    );

    // Deleting a committed user file records Deleted instead of dropping it.
    fs::rename(fixture.repo.join(&user), fixture.base.join("removed-user")).unwrap();
    let after_delete = capture_catalog(&workspace, &[]);
    assert_eq!(after_delete["files"][&user]["kind"], "deleted");

    // Modifying a broker-written file invalidates broker provenance so it is captured.
    fixture.put(&broker, b"user modified broker file");
    let after_edit = capture_catalog(&workspace, &[]);
    assert_eq!(
        after_edit["files"][&broker]["sha256"],
        sha(b"user modified broker file")
    );
}

#[test]
fn broker_provenance_rejects_symlinks_hard_links_renamed_uuids_and_bad_xattrs() {
    let fixture = Fixture::new();
    fixture.setup();
    let broker = write_broker_file(&fixture, b"real broker bytes");
    let root = open_root(&fixture.repo).unwrap();
    assert!(is_broker_attachment(&root, &broker).unwrap());

    #[cfg(unix)]
    {
        // Symlink pointing at a real broker attachment must not be skipped.
        let link_name = format!(
            "{WORKSPACE_ATTACHMENT_PREFIX}{}",
            Uuid::new_v4().hyphenated()
        );
        symlink(&broker, fixture.repo.join(&link_name)).unwrap();
        assert!(!is_broker_attachment(&root, &link_name).unwrap());
    }

    // Renamed broker attachment has mismatched UUID in its provenance marker.
    let renamed_src = write_broker_file(&fixture, b"renamed broker bytes");
    let renamed_dst = format!(
        "{WORKSPACE_ATTACHMENT_PREFIX}{}",
        Uuid::new_v4().hyphenated()
    );
    fs::rename(
        fixture.repo.join(&renamed_src),
        fixture.repo.join(&renamed_dst),
    )
    .unwrap();
    assert!(!is_broker_attachment(&root, &renamed_dst).unwrap());

    // Oversized (> 128 bytes) provenance marker must return Ok(false), not Err.
    let oversized = write_user_attachment_file(&fixture, b"oversized xattr");
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;
        let file = OpenOptions::new()
            .write(true)
            .open(fixture.repo.join(&oversized))
            .unwrap();
        let attr = CString::new("user.checklist.broker_attachment").unwrap();
        let big = [b'x'; 200];
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                attr.as_ptr(),
                big.as_ptr().cast(),
                big.len(),
                0,
            )
        };
        assert_eq!(rc, 0);
    }
    #[cfg(windows)]
    {
        let ads = format!(
            "{}:checklist.broker_attachment",
            fixture.repo.join(&oversized).display()
        );
        fs::write(&ads, [b'x'; 200]).unwrap();
    }
    assert!(!is_broker_attachment(&root, &oversized).unwrap());

    // Hard-linked broker attachment (nlink == 2) must not be skipped.
    fs::hard_link(fixture.repo.join(&broker), fixture.base.join("hard-link")).unwrap();
    assert!(!is_broker_attachment(&root, &broker).unwrap());
}
