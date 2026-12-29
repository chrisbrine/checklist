//! Linux tests of the source job as an ordinary user (skipped as root).

use super::*;
use crate::staging::helper::{code, credential_ids, unnamed_output};
use checklist_cli_capture::evidence_ops::{
    LINUX_FRAME_LIMIT, LINUX_SOURCE_REPORT_FRAME_LIMIT, SourceLimitDetails, extract_limit_details,
    read_bounded_frame,
};
use std::{
    fs, io::Read, os::unix::{fs::{MetadataExt, PermissionsExt}, process::ExitStatusExt},
    path::PathBuf, process::{Command, ExitStatus},
};

struct Repo { base: PathBuf, path: PathBuf }

impl Repo {
    fn new() -> Option<Self> {
        if credential_ids()[0].0 == 0 {
            eprintln!("skipped: the source job tests need an ordinary (non-root) user");
            return None;
        }
        let base = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("cl-source-{}", uuid::Uuid::new_v4()));
        let path = base.join("repo");
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let repo = Self { base, path };
        fs::write(repo.path.join("tracked.txt"), b"tracked\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "tracked.txt"], &["commit", "-q", "-m", "fixture"]] { repo.git(args); }
        fs::write(repo.path.join("untracked.txt"), b"untracked\n").unwrap();
        Some(repo)
    }

    fn git(&self, args: &[&str]) {
        let exit = Command::new("/usr/bin/git").env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.email=fixture@example.test", "-c", "user.name=Fixture"]).args(args)
            .current_dir(&self.path).output().unwrap();
        assert!(exit.status.success(), "{}", String::from_utf8_lossy(&exit.stderr));
    }

    fn request(&self, pin: (u64, u64)) -> SourceRequest {
        SourceRequest {
            user: credential_ids()[0], workspace_path: self.path.to_str().unwrap().to_owned(),
            pin, include_paths: Vec::new(), additional_paths: Vec::new(), budget_ms: 20_000,
        }
    }

    fn pin(&self) -> (u64, u64) {
        let seen = fs::metadata(&self.path).unwrap();
        (seen.dev(), seen.ino())
    }
}

impl Drop for Repo { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.base); } }

fn dummy_request(include_paths: Vec<String>) -> SourceRequest {
    SourceRequest {
        user: (1000, 1000), workspace_path: "/tmp".into(), pin: (0, 0),
        include_paths, additional_paths: Vec::new(), budget_ms: 10_000,
    }
}

#[test]
fn the_helper_side_captures_a_git_workspace_at_its_pinned_host_path() {
    let Some(repo) = Repo::new() else { return };
    let mut output = unnamed_output().unwrap();
    let captured = capture(&repo.request(repo.pin()), credential_ids(), &mut output).unwrap();
    let report = serde_json::to_value(&captured).unwrap();
    assert_eq!(report["bytes"].as_u64(), Some(output.metadata().unwrap().len()));
    assert_eq!(report["git_path"], "/usr/bin/git");
    assert!(report["base_revision"].is_string(), "{report}");
    output.rewind().unwrap();
    let mut archive = Vec::new();
    output.read_to_end(&mut archive).unwrap();
    let text = String::from_utf8_lossy(&archive);
    assert!(text.contains("tracked\n") && text.contains("untracked\n"));
    let frame = serde_json::to_vec(&Report::Captured(Box::new(captured))).unwrap();
    assert!(matches!(serde_json::from_slice::<Report>(&frame), Ok(Report::Captured(_))));
}

#[test]
fn the_helper_side_refuses_another_pin_or_another_user() {
    let Some(repo) = Repo::new() else { return };
    let (device, inode) = repo.pin();
    let mut output = unnamed_output().unwrap();
    assert_eq!(code(&capture(&repo.request((device, inode + 1)), credential_ids(), &mut output).err().unwrap()), "ROOT_MISMATCH");
    let mut other = repo.request(repo.pin());
    other.user.0 += 1;
    assert_eq!(code(&capture(&other, credential_ids(), &mut output).err().unwrap()), "FILE_ACCESS_REQUIRED");
    assert_eq!(output.metadata().unwrap().len(), 0);
}

#[test]
fn missing_additional_file_code_survives_helper_boundary() {
    for (input, expected) in [
        ("SOURCE_ADDITIONAL_FILE_REQUIRED", "SOURCE_ADDITIONAL_FILE_REQUIRED"),
        ("SOURCE_SCOPE_PATH_NOT_FOUND", "SOURCE_SCOPE_PATH_NOT_FOUND"),
        ("unexpected", "FILE_ACCESS_REQUIRED"),
    ] {
        assert_eq!(code(&super::super::known(input)), expected);
    }
}

#[test]
fn helper_source_supports_scoped_include_paths_and_validated_limit_reports() {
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
    let job = Job::Source(dummy_request(Vec::new()));
    let mut details = SourceLimitDetails::archive_bytes(2_000_000_000, 1_073_741_824);
    details.next_action = "untrusted".into();
    let frame = serde_json::to_vec(&Report::RefusedLimit(details.clone())).unwrap();
    let err = super::super::read_report(&job, ExitStatus::from_raw(0), &frame).err().unwrap();
    let clean = extract_limit_details(&err).expect("structured details");
    assert_eq!((err.to_string().as_str(), clean.dimension.as_str(), clean.measured), ("SOURCE_LIMIT_EXCEEDED", "archive_bytes", 2_000_000_000));
    assert_ne!(clean.next_action, "untrusted");
    for bad in [
        SourceLimitDetails { dimension: "evil".into(), ..details },
        SourceLimitDetails::archive_bytes(2_000_000_000, 8),
    ] {
        let raw = serde_json::to_vec(&Report::RefusedLimit(bad)).unwrap();
        assert_eq!(super::super::read_report(&job, ExitStatus::from_raw(0), &raw).err().unwrap().to_string(), "FILE_ACCESS_REQUIRED");
    }
}

#[test]
fn helper_exchange_reports_scope_metadata_limit_above_64kib_and_accepts_large_source_reports() {
    let big: Vec<String> = (0..650).map(|i| format!("Assets/Scripts/Module_{i:04}/{}", "p".repeat(80))).collect();
    let req = dummy_request(big);
    assert!(serde_json::to_vec(&Job::Source(req.clone())).unwrap().len() as u64 > LINUX_FRAME_LIMIT);
    let _guard = SOURCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for err in [
        exchange(&Job::Source(req.clone()), None, reserve_source().unwrap()).err().unwrap(),
        invoke_source(req, reserve_source().unwrap()).err().unwrap(),
    ] {
        let d = extract_limit_details(&err).expect("structured scope_metadata_bytes");
        assert_eq!((err.to_string().as_str(), d.dimension.as_str(), d.limit), ("SOURCE_LIMIT_EXCEEDED", "scope_metadata_bytes", 24_576));
        assert!(d.measured > LINUX_FRAME_LIMIT && d.next_action.contains("include_paths"));
    }
    let inst: Vec<_> = (0..220).map(|i| serde_json::json!({"path": format!("docs/agents/r_{i:03}_{}.md", "a".repeat(35)), "sha256": "0".repeat(64)})).collect();
    let inc: Vec<String> = (0..220).map(|i| format!("s/{i:03}/{}", "b".repeat(85))).collect();
    let warns: Vec<_> = (0..20).map(|i| serde_json::json!({"code": "ACCIDENTAL_TICKET_OUTPUT", "path": format!("evidence/{i:02}/{}.log", "c".repeat(550)), "guidance": "Keep reports outside tracked sources."})).collect();
    let frame = serde_json::to_vec(&serde_json::json!({
        "captured": {
            "bytes": 123, "archive_sha256": "a".repeat(64), "sha256": "b".repeat(64),
            "base_revision": null, "index_sha256": "c".repeat(64),
            "git_path": "/usr/bin/git", "git_version": "git version 2.43.0",
            "instruction_refs": inst, "warnings": warns,
            "relevance": {"mode": "scoped", "include_paths": inc, "captured_file_count": 220, "excluded_unrelated_edits": {"tracked_changed_count": 0, "untracked_count": 0, "total_count": 0, "sample_paths": [], "sample_truncated": false}}
        }
    })).unwrap();
    assert!(frame.len() as u64 > LINUX_FRAME_LIMIT && (frame.len() as u64) <= LINUX_SOURCE_REPORT_FRAME_LIMIT);
    let bounded = read_bounded_frame(&frame[..], LINUX_SOURCE_REPORT_FRAME_LIMIT).unwrap();
    assert!(matches!(super::super::read_report(&Job::Source(dummy_request(Vec::new())), ExitStatus::from_raw(0), &bounded), Ok(Report::Captured(_))));
}
