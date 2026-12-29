use super::*;
use std::{
    fs::{self, OpenOptions},
    sync::atomic::{AtomicU64, Ordering},
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "cl-ev-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_dir_handle(path: &Path) -> File {
    #[cfg(unix)]
    {
        File::open(path).unwrap()
    }
    #[cfg(windows)]
    {
        checklist_client::transport::win32::fs::open_nofollow(path, false).unwrap()
    }
}

fn assert_dir_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o700);
    }
    #[cfg(windows)]
    {
        let dir = open_dir_handle(path);
        assert!(checklist_client::transport::win32::dacl::verify_user_only_dacl(&dir).is_ok());
    }
}

#[test]
fn evidence_workspace_creates_private_dirs_and_rejects_scratch_or_overlap() {
    let (base, ws) = (TempDir::new("ws"), TempDir::new("repo"));
    let paths = prepare_evidence_dirs(&base.0, Some(&ws.0), "CL-325", "att_1").unwrap();
    assert_dir_private(&paths.evidence_dir);
    assert_dir_private(&paths.scratch_dir);
    assert!(prepare_evidence_dirs(&ws.0, Some(&ws.0), "CL-325", "att_1").is_err());
    assert!(sanitize_segment("../bad").is_err() && sanitize_segment("a/b").is_err());
    for bad in [
        "scratch/tmp.log",
        paths.scratch_dir.join("tmp.log").to_str().unwrap(),
    ] {
        assert_eq!(
            parse_evidence_selector(&paths.evidence_dir, &paths.scratch_dir, bad)
                .unwrap_err()
                .to_string(),
            "SCRATCH_EVIDENCE_REFUSED"
        );
    }
    fs::write(paths.evidence_dir.join("ok.txt"), b"evidence bytes").unwrap();
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(base.0.join("out.tmp"))
        .unwrap();
    let ev_dir = open_dir_handle(&paths.evidence_dir);
    assert_eq!(
        stage_file_from_dir(&ev_dir, "ok.txt", 1024, &mut out, || Ok(()))
            .unwrap()
            .0,
        14
    );
    assert!(paths.evidence_dir.join("ok.txt").exists());
}

#[test]
fn hash_without_copy_handles_over_500_mib_sparse_file_and_refuses_symlinks() {
    let ws = TempDir::new("big");
    let len = 512 * 1024 * 1024_u64;
    File::create(ws.0.join("build.bin"))
        .unwrap()
        .set_len(len)
        .unwrap();
    let dir = open_dir_handle(&ws.0);
    let d = hash_file_from_dir(&dir, "build.bin", || Ok(())).unwrap();
    assert_eq!(
        (d.size, d.relative_path.as_str(), d.sha256.len()),
        (len, "build.bin", 64)
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hosts", ws.0.join("escape")).unwrap();
        assert_eq!(
            hash_file_from_dir(&dir, "escape", || Ok(()))
                .unwrap_err()
                .to_string(),
            "SOURCE_PATH_OUTSIDE_SCOPE"
        );
    }
    #[cfg(windows)]
    {
        let outside = TempDir::new("outside");
        fs::write(outside.0.join("secret.txt"), b"secret").unwrap();
        let junc = ws.0.join("escape");
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junc)
            .arg(&outside.0)
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(
            hash_file_from_dir(&dir, "escape/secret.txt", || Ok(()))
                .unwrap_err()
                .to_string(),
            "SOURCE_PATH_OUTSIDE_SCOPE"
        );
        let _ = fs::remove_dir(&junc);
    }
}

#[test]
fn inspect_verifies_exact_range_and_refuses_changed_or_missing() {
    let ws = TempDir::new("inspect");
    fs::write(ws.0.join("artifact.txt"), b"0123456789abcdef").unwrap();
    let dir = open_dir_handle(&ws.0);
    let h = hash_file_from_dir(&dir, "artifact.txt", || Ok(())).unwrap();
    let spec = InspectSpec {
        relative_path: "artifact.txt",
        expected_size: h.size,
        expected_sha256: &h.sha256,
        offset: 4,
        length: 6,
    };
    let mut buf = Vec::new();
    assert!(matches!(
        inspect_file_from_dir(&dir, &spec, &mut buf, || Ok(())).unwrap(),
        InspectOutcome::Verified {
            size: 16,
            offset: 4,
            length: 6,
            ..
        }
    ));
    assert_eq!(buf, b"456789");
    fs::write(ws.0.join("artifact.txt"), b"0123456789abcdeX").unwrap();
    assert!(matches!(
        inspect_file_from_dir(&dir, &spec, &mut Vec::new(), || Ok(())).unwrap(),
        InspectOutcome::Changed { .. }
    ));
    fs::rename(ws.0.join("artifact.txt"), ws.0.join("moved.txt")).unwrap();
    assert!(matches!(
        inspect_file_from_dir(&dir, &spec, &mut Vec::new(), || Ok(())).unwrap(),
        InspectOutcome::Missing { .. }
    ));
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn accidental_ticket_outputs_warn_without_flagging_normal_sources() {
    let warns = detect_accidental_ticket_outputs(&[
        "src/main.rs",
        "README.md",
        "run.log",
        "shot.png",
        "qa-report.md",
        "tmp/out.txt",
        "artifacts/b.bin",
        "evidence/a.txt",
        ".checklist-tmp",
    ]);
    let flagged: Vec<&str> = warns.iter().filter_map(|w| w["path"].as_str()).collect();
    assert_eq!(
        flagged,
        [
            "run.log",
            "shot.png",
            "qa-report.md",
            "tmp/out.txt",
            "artifacts/b.bin",
            "evidence/a.txt",
            ".checklist-tmp"
        ]
    );

    let long_paths: Vec<String> = (0..50)
        .map(|i| format!("evidence/{i:02}/{}.log", "x".repeat(900)))
        .collect();
    let refs: Vec<&str> = long_paths.iter().map(String::as_str).collect();
    let bounded = detect_accidental_ticket_outputs(&refs);
    assert!(!bounded.is_empty() && bounded.len() < 50);
    assert!(serde_json::to_vec(&bounded).unwrap().len() <= 16 * 1024);
}
