//! Linux tests of the source job as an ordinary user: the helper side captures a
//! temporary Git repository through its pinned host path, and a second capture on the
//! host gets a busy code. As root they skip, as the file staging tests do.

use super::*;
use crate::staging::helper::{code, credential_ids, unnamed_output};
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    process::Command,
};

struct Repo {
    base: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A committed repository with one tracked and one untracked file, or `None` as root.
    fn new() -> Option<Self> {
        if credential_ids()[0].0 == 0 {
            eprintln!("skipped: the source job tests need an ordinary (non-root) user");
            return None;
        }
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        let base = parent.join(format!("cl-source-{}", uuid::Uuid::new_v4()));
        let path = base.join("repo");
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let repo = Self { base, path };
        fs::write(repo.path.join("tracked.txt"), b"tracked\n").unwrap();
        repo.git(&["init", "-q"]);
        repo.git(&["add", "tracked.txt"]);
        repo.git(&["commit", "-q", "-m", "fixture"]);
        fs::write(repo.path.join("untracked.txt"), b"untracked\n").unwrap();
        Some(repo)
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
            .current_dir(&self.path)
            .output()
            .unwrap();
        assert!(
            exit.status.success(),
            "{}",
            String::from_utf8_lossy(&exit.stderr)
        );
    }

    fn request(&self, pin: (u64, u64)) -> SourceRequest {
        SourceRequest {
            user: credential_ids()[0],
            workspace_path: self.path.to_str().unwrap().to_owned(),
            pin,
            include_paths: Vec::new(),
            additional_paths: Vec::new(),
            budget_ms: 20_000,
        }
    }

    fn pin(&self) -> (u64, u64) {
        let seen = fs::metadata(&self.path).unwrap();
        (seen.dev(), seen.ino())
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn the_helper_side_captures_a_git_workspace_at_its_pinned_host_path() {
    let Some(repo) = Repo::new() else {
        return;
    };
    let mut output = unnamed_output().unwrap();
    let captured = capture(&repo.request(repo.pin()), credential_ids(), &mut output).unwrap();
    let report = serde_json::to_value(&captured).unwrap();
    assert_eq!(
        report["bytes"].as_u64(),
        Some(output.metadata().unwrap().len())
    );
    assert_eq!(report["git_path"], "/usr/bin/git");
    assert!(report["base_revision"].is_string(), "{report}");
    output.rewind().unwrap();
    let mut archive = Vec::new();
    output.read_to_end(&mut archive).unwrap();
    let text = String::from_utf8_lossy(&archive);
    assert!(text.contains("tracked\n") && text.contains("untracked\n"));
    // The report survives the helper's frame both ways.
    let frame = serde_json::to_vec(&Report::Captured(Box::new(captured))).unwrap();
    assert!(matches!(
        serde_json::from_slice::<Report>(&frame),
        Ok(Report::Captured(_))
    ));
}

#[test]
fn the_helper_side_refuses_another_pin_or_another_user() {
    let Some(repo) = Repo::new() else {
        return;
    };
    let (device, inode) = repo.pin();
    let mut output = unnamed_output().unwrap();
    let moved = capture(
        &repo.request((device, inode + 1)),
        credential_ids(),
        &mut output,
    );
    assert_eq!(code(&moved.err().unwrap()), "ROOT_MISMATCH");
    let mut other = repo.request(repo.pin());
    other.user.0 += 1;
    let refused = capture(&other, credential_ids(), &mut output)
        .err()
        .unwrap();
    assert_eq!(code(&refused), "FILE_ACCESS_REQUIRED");
    assert_eq!(output.metadata().unwrap().len(), 0);
}

#[test]
fn missing_additional_file_code_survives_helper_boundary() {
    let reason = "SOURCE_ADDITIONAL_FILE_REQUIRED";
    assert_eq!(code(&super::super::known(reason)), reason);
    assert_eq!(
        code(&super::super::known("SOURCE_SCOPE_PATH_NOT_FOUND")),
        "SOURCE_SCOPE_PATH_NOT_FOUND"
    );
    assert_eq!(
        code(&super::super::known("unexpected")),
        "FILE_ACCESS_REQUIRED"
    );
}

#[test]
fn helper_source_supports_scoped_include_paths_and_validated_limit_reports() {
    use checklist_cli_capture::evidence_ops::{SourceLimitDetails, extract_limit_details};
    use std::os::unix::process::ExitStatusExt;
    if let Some(repo) = Repo::new() {
        fs::write(repo.path.join("AGENTS.md"), b"rules\n").unwrap();
        fs::write(repo.path.join("unrelated.txt"), b"outside\n").unwrap();
        let mut req = repo.request(repo.pin());
        req.include_paths = vec!["tracked.txt".into()];
        let mut out = unnamed_output().unwrap();
        let report = serde_json::to_value(capture(&req, credential_ids(), &mut out).unwrap()).unwrap();
        assert_eq!(report["relevance"]["mode"], "scoped");
        assert_eq!(report["relevance"]["excluded_unrelated_edits"]["untracked_count"], 2);
    }
    let job = Job::Source(SourceRequest {
        user: (1000, 1000), workspace_path: "/tmp".into(), pin: (0, 0),
        include_paths: Vec::new(), additional_paths: Vec::new(), budget_ms: 1000,
    });
    let mut details = SourceLimitDetails::archive_bytes(2_000_000_000, 1_073_741_824);
    details.next_action = "untrusted".into();
    let frame = serde_json::to_vec(&Report::RefusedLimit(details.clone())).unwrap();
    let err = super::super::read_report(&job, std::process::ExitStatus::from_raw(0), &frame).err().unwrap();
    let clean = extract_limit_details(&err).expect("structured details");
    assert_eq!((err.to_string().as_str(), clean.dimension.as_str(), clean.measured), ("SOURCE_LIMIT_EXCEEDED", "archive_bytes", 2_000_000_000));
    assert_ne!(clean.next_action, "untrusted");
    details.dimension = "evil".into();
    let bad = serde_json::to_vec(&Report::RefusedLimit(details)).unwrap();
    assert_eq!(super::super::read_report(&job, std::process::ExitStatus::from_raw(0), &bad).err().unwrap().to_string(), "FILE_ACCESS_REQUIRED");
}
