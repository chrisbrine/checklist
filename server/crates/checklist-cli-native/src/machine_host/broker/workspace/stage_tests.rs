use super::*;

fn fixture() -> Request {
    Request {
        user: (501, 20),
        workspace: "/fixture/unopened".into(),
        binding: crate::machine_host::broker::mac_channel::tests::fixture_binding(),
        path: "fixture".into(),
        limit: 1024,
        budget_ms: 500,
        op: Op::Stage,
    }
}

#[test]
fn mac_supervisor_staging_requires_exact_nonroot_real_and_effective_credentials() {
    let mut file = BoundWorkspace::staging_output().unwrap();
    for ids in [
        [(0, 20), (0, 20)],
        [(501, 0), (501, 0)],
        [(502, 20), (502, 20)],
        [(501, 20), (501, 21)],
        [(501, 21), (501, 20)],
    ] {
        assert_eq!(
            capture(fixture(), ids, &mut file).unwrap_err().to_string(),
            "FILE_ACCESS_REQUIRED"
        );
    }
    assert_ne!(
        capture(fixture(), [(501, 20); 2], &mut file)
            .unwrap_err()
            .to_string(),
        "FILE_ACCESS_REQUIRED"
    );
    assert_eq!(file.metadata().unwrap().len(), 0);
}
struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from("/private/tmp")
            .join(format!("checklist-mac-stage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn request(&self, path: &str) -> Request {
        use std::os::unix::fs::MetadataExt;
        let mut request = fixture();
        request.workspace = self.0.join("workspace");
        request.path = path.into();
        let metadata = request.workspace.metadata().unwrap();
        request.binding.root_fingerprint = Digest::canonical(&(
            "checklist-cli-workspace-v1",
            &request.binding.root_ref,
            metadata.dev().to_string(),
            metadata.ino().to_string(),
        ))
        .unwrap();
        request
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mac_supervisor_staging_writes_exact_attachment_and_icon_bytes() {
    use std::fs;
    let fixture = Fixture::new();
    let workspace = fixture.0.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let icon = b"\x89PNG\r\n\x1a\n\0\x01\xff";
    let attachment = b"attachment\0\x01\xff\n";
    for (path, expected) in [
        ("icon.png", icon.as_slice()),
        ("note.txt", attachment.as_slice()),
    ] {
        fs::write(workspace.join(path), expected).unwrap();
        let mut output = BoundWorkspace::staging_output().unwrap();
        let result = capture(fixture.request(path), [(501, 20); 2], &mut output).unwrap();
        assert_eq!(
            result,
            (expected.len() as u64, Digest::hash(expected).to_string())
        );
        output.rewind().unwrap();
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
}

#[test]
fn mac_supervisor_staging_refuses_symlink_and_replaced_workspace_root() {
    use std::{fs, os::unix::fs::symlink};
    let fixture = Fixture::new();
    let workspace = fixture.0.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let request = fixture.request("file");
    let mut through_link = fixture.request("file");
    let alias = fixture.0.join("alias");
    symlink(&workspace, &alias).unwrap();
    through_link.workspace = alias;
    let mut output = BoundWorkspace::staging_output().unwrap();
    assert!(capture(through_link, [(501, 20); 2], &mut output).is_err());
    fs::rename(&workspace, fixture.0.join("former")).unwrap();
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("file"), "different root").unwrap();
    assert!(capture(request, [(501, 20); 2], &mut output).is_err());
    assert_eq!(output.metadata().unwrap().len(), 0);
}
