use super::*;
use crate::source_capture::{paths::open_git_root as open_root, workspace::identity};
use checklist_client::commands::BrokerBinding;
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::Command,
};
use uuid::Uuid;

mod instructions;
mod limits;
mod pinned;
mod provenance;
mod scoped;

struct Fixture {
    base: PathBuf,
    repo: PathBuf,
    trash: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let (parent, trash) = crate::fixture_folders();
        let base = parent.join(format!("checklist-6d-{}", Uuid::new_v4()));
        let repo = base.join("repo");
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&repo).unwrap();
        Self { base, repo, trash }
    }

    fn git(&self, args: &[&str]) {
        let exit = Command::new("/usr/bin/git")
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.email=fixture@example.test",
                "-c",
                "user.name=Fixture",
            ])
            .args(args)
            .current_dir(&self.repo)
            .output()
            .unwrap();
        assert!(
            exit.status.success(),
            "fixture git: {}",
            String::from_utf8_lossy(&exit.stderr)
        );
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let file = self.repo.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }

    fn setup(&self) {
        self.git(&["init", "-q"]);
        self.put(".gitignore", b"private.txt\n");
        self.put("tracked.txt", b"head bytes\n");
        self.put("staged-delete.txt", b"retired content\n");
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "synthetic"]);
        self.put("tracked.txt", b"index bytes\n");
        self.git(&["add", "tracked.txt"]);
        self.put("tracked.txt", b"dirty workspace bytes\n");
        // Represent a staged deletion without deleting any workspace file.
        self.git(&["update-index", "--force-remove", "staged-delete.txt"]);
        fs::rename(
            self.repo.join("staged-delete.txt"),
            self.base.join("staged-delete.txt"),
        )
        .unwrap();
        self.put("extra.txt", b"untracked bytes\n");
        self.put(
            "manual/rules.md",
            b"instructions from the captured regular file\n",
        );
        self.put("private.txt", b"ignored synthetic bytes\n");
        fs::set_permissions(
            self.repo.join("tracked.txt"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("manual/rules.md", self.repo.join("rules-link")).unwrap();
        symlink("rules-link", self.repo.join("AGENTS.md")).unwrap();
    }

    fn binding(&self) -> BrokerBinding {
        let pin = identity(&open_root(&self.repo).unwrap()).unwrap();
        let root = sha(&serde_jcs::to_vec(&(
            "checklist-cli-workspace-v1",
            "fixture-root",
            pin.0.to_string(),
            pin.1.to_string(),
        ))
        .unwrap());
        BrokerBinding {
            workspace_id: "workspace-fixture".into(),
            root_ref: "fixture-root".into(),
            root_fingerprint: serde_json::from_value(json!(root)).unwrap(),
            provider: "codex".into(),
            binding_scope: "codex_cli".into(),
            native_installation: "fixture-provider".into(),
            conversation: "d1577c57-35a9-4ef9-b635-9227ff276f77".into(),
            subagent: None,
            parent_session: None,
            roles: ["worker".into()].into(),
            capabilities: ["work_submit".into()].into(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::rename(&self.base, self.trash.join(self.base.file_name().unwrap()))
            .expect("move owned fixture to Trash");
    }
}

fn catalog(bytes: &[u8]) -> (&[u8], Value) {
    let length = u64::from_be_bytes(bytes[bytes.len() - 8..].try_into().unwrap()) as usize;
    let offset = bytes.len() - 8 - length;
    let catalog = &bytes[offset..bytes.len() - 8];
    (catalog, serde_json::from_slice(catalog).unwrap())
}

#[test]
fn leaf_lookup_stays_beneath_root_when_parent_moves() {
    let fixture = Fixture::new();
    fixture.put("nested/source", b"synthetic bytes");
    symlink("source", fixture.repo.join("nested/link")).unwrap();
    let root = open_root(&fixture.repo).unwrap();
    let file = Leaf::at(&root, "nested/source").unwrap();
    let link = Leaf::at(&root, "nested/link").unwrap();
    let observed_file = file.stat().unwrap();
    let observed_link = link.stat().unwrap();

    // Move the directory after observation and before the bytes are opened.
    fs::rename(fixture.repo.join("nested"), fixture.base.join("moved")).unwrap();
    assert_eq!(
        file.open_file(&observed_file).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        link.read_link(&observed_link).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        fs::read(fixture.base.join("moved/source")).unwrap(),
        b"synthetic bytes"
    );
}

#[test]
fn captures_dirty_file_and_staged_directory_replacements() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("file-to-dir", b"old regular file");
    fixture.put("dir-to-file/deep/child", b"old tracked child");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "synthetic"]);
    for path in ["file-to-dir", "dir-to-file"] {
        fs::rename(fixture.repo.join(path), fixture.base.join(path)).unwrap();
    }
    fixture.put("file-to-dir/new", b"new untracked child");
    fixture.put("dir-to-file", b"new staged file");
    fixture.git(&["add", "-A", "--", "dir-to-file"]);

    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    let mut archive = Vec::new();
    capture(
        &workspace,
        CaptureSelection::default(),
        &mut archive,
        || Ok(()),
        Git::select,
    )
    .unwrap();
    let (_, index) = catalog(&archive);
    let files = &index["files"];
    for path in ["file-to-dir", "dir-to-file/deep/child"] {
        assert_eq!(files[path]["kind"], "deleted");
    }
    for (path, expected) in [
        ("file-to-dir/new", b"new untracked child".as_slice()),
        ("dir-to-file", b"new staged file".as_slice()),
    ] {
        let offset = files[path]["offset"].as_u64().unwrap() as usize;
        let length = files[path]["size"].as_u64().unwrap() as usize;
        assert_eq!(&archive[offset..offset + length], expected);
        assert_eq!(files[path]["sha256"], sha(expected));
    }

    fs::rename(
        fixture.repo.join("dir-to-file"),
        fixture.base.join("staged-file"),
    )
    .unwrap();
    symlink("file-to-dir", fixture.repo.join("dir-to-file")).unwrap();
    assert_eq!(
        capture(
            &workspace,
            CaptureSelection::default(),
            io::sink(),
            || Ok(()),
            Git::select,
        )
        .err()
        .unwrap()
        .to_string(),
        "SOURCE_PATH_OUTSIDE_SCOPE"
    );
}

#[test]
fn plan_and_write_count_offsets_and_detect_equal_length_file_changes() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("first", b"before");
    fixture.put("second", b"stable");
    let root = open_root(&fixture.repo).unwrap();
    let git = Git::select().unwrap();
    let run_once = || {
        let plan = build_plan(&root, &git, CaptureSelection::default()).unwrap();
        let mut writer = ArchiveWriter {
            destination: io::sink(),
            hash: None,
            bytes: 0,
            limit: MAX_BYTES,
        };
        let (index, _) = write_plan(&root, &plan, &mut writer).unwrap();
        assert!(writer.hash.is_none());
        assert_eq!(writer.bytes, MAGIC.len() as u64 + 12);
        index.files
    };
    let first = run_once();
    fixture.put("first", b"edited");
    let second = run_once();
    assert!(first["first"] != second["first"]);
    assert!(first["second"] == second["second"]);
    assert!(matches!(second["first"], Entry::File { offset, .. } if offset == MAGIC.len() as u64));
    assert!(
        matches!(second["second"], Entry::File { offset, .. } if offset == MAGIC.len() as u64 + 6)
    );
}

#[test]
fn linux_native_git_fixture() {
    let fixture = Fixture::new();
    fixture.setup();
    let binding = fixture.binding();
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &binding).unwrap();
    let verifications = std::cell::Cell::new(0);
    let (mut stage, captured) = stage(&workspace, CaptureSelection::default(), || {
        verifications.set(verifications.get() + 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(verifications.get(), 2);
    let stat = stage.metadata().unwrap();
    assert_eq!(Observation::from(&stat).links, 0);
    assert_eq!(stat.permissions().mode() & 0o777, 0o600);
    let mut archive = Vec::new();
    stage.read_to_end(&mut archive).unwrap();
    let checks = std::cell::Cell::new(0);
    let changed = super::stage(&workspace, CaptureSelection::default(), || {
        checks.set(checks.get() + 1);
        if checks.get() == 2 {
            return Err(refused("LAUNCH_CHANGED"));
        }
        Ok(())
    });
    assert_eq!(changed.err().unwrap().to_string(), "LAUNCH_CHANGED");
    assert_native_manifest(&fixture, &archive, &captured);
    save_native_capture(&archive, captured, binding);
}

fn assert_native_manifest(fixture: &Fixture, archive: &[u8], captured: &CapturedSource) {
    let (manifest, index) = catalog(archive);
    let files = &index["files"];
    assert_eq!(captured.bytes as usize, archive.len());
    assert_eq!(captured.sha256, sha(manifest));
    assert_eq!(captured.archive_sha256, sha(archive));
    println!("Synthetic archive SHA-256 {}", captured.archive_sha256);
    assert_eq!(
        captured.index_sha256,
        sha(&fs::read(fixture.repo.join(".git/index")).unwrap())
    );
    for (path, expected) in [
        ("tracked.txt", b"dirty workspace bytes\n".as_slice()),
        ("extra.txt", b"untracked bytes\n"),
    ] {
        let offset = files[path]["offset"].as_u64().unwrap() as usize;
        let bytes = files[path]["size"].as_u64().unwrap() as usize;
        assert_eq!(&archive[offset..offset + bytes], expected);
        assert_eq!(files[path]["sha256"], sha(expected));
    }
    assert!(files["private.txt"].is_null());
    assert_eq!(files["tracked.txt"]["executable"], true);
    assert_eq!(files["staged-delete.txt"]["kind"], "deleted");
    let instruction = &captured.instruction_refs[0];
    assert_eq!(instruction["link_chain"][1]["target"], "manual/rules.md");
    assert_eq!(instruction["resolved_path"], "manual/rules.md");
    assert_eq!(instruction["sha256"], files["manual/rules.md"]["sha256"]);
}

fn save_native_capture(archive: &[u8], captured: CapturedSource, binding: BrokerBinding) {
    if let Some(gate) = std::env::var_os("CHECKLIST_6D_SCRATCH") {
        let gate = PathBuf::from(gate);
        for (path, bytes) in [
            ("6d-source.archive", archive),
            (
                "6d-source.json",
                &serde_json::to_vec(&json!({
                    "capture":captured,"binding":binding
                }))
                .unwrap(),
            ),
        ] {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(gate.join(path))
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
    }
}

fn capture_err(workspace: &BoundWorkspace, additional: &[String]) -> String {
    let sel = CaptureSelection { include_paths: &[], additional_paths: additional };
    capture(workspace, sel, io::sink(), || Ok(()), Git::select).err().unwrap().to_string()
}

#[test]
fn refuses_escaped_paths_links_and_replaced_roots() {
    let fixture = Fixture::new();
    fixture.setup();
    let binding = fixture.binding();
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &binding).unwrap();
    let outside = fixture.base.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("outside.txt"), b"outside bytes").unwrap();
    for path in ["../outside/outside.txt".to_owned(), outside.join("outside.txt").display().to_string()] {
        assert_eq!(capture_err(&workspace, &[path]), "SOURCE_PATH_OUTSIDE_SCOPE");
    }
    for (name, target) in [("escape", "../outside/outside.txt"), ("ancestor", "../outside")] {
        symlink(target, fixture.repo.join(name)).unwrap();
    }
    let ancestor = ["ancestor/outside.txt".into()];
    assert!(capture(&workspace, CaptureSelection { include_paths: &[], additional_paths: &ancestor }, io::sink(), || Ok(()), Git::select).is_err());
    assert_eq!(capture_err(&workspace, &[]), "SOURCE_PATH_OUTSIDE_SCOPE");
    fs::rename(&fixture.repo, fixture.base.join("former")).unwrap();
    fs::create_dir(&fixture.repo).unwrap();
    assert!(BoundWorkspace::from_observed_root(&fixture.repo, &binding).is_err());
    assert_eq!(capture_err(&workspace, &[]), "ROOT_MISMATCH");
}

#[test]
fn source_limits_match_the_owner_values() {
    assert_eq!(MAX_BYTES, 1_073_741_824);
    assert_eq!(MAX_FILES, 50_000);
}

#[test]
fn archive_limit_counts_every_byte_at_the_boundary() {
    let mut writer = ArchiveWriter {
        destination: Vec::new(),
        hash: None,
        bytes: 0,
        limit: 8,
    };
    writer.write_all(b"12345678").unwrap();
    let over = writer.write(b"9").unwrap_err();
    assert_eq!(over.to_string(), "SOURCE_LIMIT_EXCEEDED");
    let details = checklist_domain::source_capture::extract_limit_details(&over).unwrap();
    assert_eq!(details.dimension, "archive_bytes");
    assert_eq!(details.measured, 9);
    assert_eq!(details.limit, 8);
    assert_eq!(writer.destination, b"12345678");
}

#[test]
fn file_limit_refuses_one_record_past_the_boundary() {
    let at_limit = "a\0".repeat(MAX_FILES);
    assert_eq!(
        records_with_dim(at_limit.as_bytes(), "tracked_files_count")
            .unwrap()
            .count(),
        MAX_FILES
    );
    let over = format!("{at_limit}a\0");
    let refused = records_with_dim(over.as_bytes(), "tracked_files_count")
        .err()
        .unwrap();
    assert_eq!(refused.to_string(), "SOURCE_LIMIT_EXCEEDED");
    let details = checklist_domain::source_capture::extract_limit_details(&refused).unwrap();
    assert_eq!(details.dimension, "tracked_files_count");
    assert_eq!(details.measured, MAX_FILES as u64 + 1);
    assert_eq!(details.limit, MAX_FILES as u64);
}
