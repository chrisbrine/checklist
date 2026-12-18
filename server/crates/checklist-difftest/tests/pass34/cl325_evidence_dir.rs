//! End-to-end PG 19 + MCP + broker wire tests for CL-325 (per-attempt evidence workspaces).

use super::harness::*;
use checklist_client_transport::{
    StagedFile,
    mcp::asset_input::{Asset, LocalInput},
    source::{SourceCapture, decorate_evidence_workspace},
};
use checklist_domain::evidence_wire::{
    AssetWireError, client::attach_source_warnings, take_source_wire,
};
use std::{
    fs::{self, OpenOptions, Permissions},
    io::{self, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicU64, Ordering}},
};
use tokio::time::{Duration, Instant};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p34-cl325-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct LocalEvidenceSource {
    base_tmp: PathBuf,
    tracked_ws: PathBuf,
}

impl LocalEvidenceSource {
    fn attempt_dirs(&self, task_id: &str, attempt_id: &str) -> (PathBuf, PathBuf) {
        let root = self.base_tmp.join("checklist-evidence").join(task_id).join(attempt_id);
        (root.join("evidence"), root.join("scratch"))
    }
}

impl SourceCapture for LocalEvidenceSource {
    fn evidence_workspace_info(&self, task_id: &str, attempt_id: Option<&str>) -> Option<Value> {
        let aid = attempt_id?;
        let (ev, sc) = self.attempt_dirs(task_id, aid);
        assert!(!ev.starts_with(&self.tracked_ws) && !sc.starts_with(&self.tracked_ws));
        for dir in [&ev, &sc] {
            fs::create_dir_all(dir).ok()?;
            fs::set_permissions(dir, Permissions::from_mode(0o700)).ok()?;
        }
        Some(json!({
            "status": "available", "task_id": task_id, "attempt_id": aid,
            "evidence_dir": ev.to_string_lossy(), "scratch_dir": sc.to_string_lossy(),
            "outside_tracked_sources": true, "external_reference_supported": true,
            "capability_limit": Value::Null,
        }))
    }

    fn stage_evidence_file(
        &self, (task_id, attempt_id): (&str, &str), path: &str, limit: u64, _deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        if path == "scratch" || path.starts_with("scratch/") {
            return Err(io::Error::other("SCRATCH_EVIDENCE_REFUSED"));
        }
        let (ev, _) = self.attempt_dirs(task_id, attempt_id);
        let bytes = fs::read(ev.join(path))?;
        if bytes.len() as u64 > limit {
            return Err(io::Error::other("FILE_TOO_LARGE"));
        }
        let digest = Digest::hash(&bytes).to_string();
        let staged_path = self.base_tmp.join(format!("staged-{}.bin", uuid::Uuid::new_v4()));
        let mut f = OpenOptions::new().read(true).write(true).create_new(true).open(&staged_path)?;
        f.write_all(&bytes)?;
        f.rewind()?;
        let _ = fs::remove_file(&staged_path);
        let permit = std::sync::Arc::new(tokio::sync::Semaphore::new(1)).try_acquire_owned().unwrap();
        Ok((StagedFile::new(f, permit), bytes.len() as u64, digest))
    }
}

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, _mcp_b: &mut Mcp) {
    let claim_reply = verify_server_baseline_on_claim_and_resume(env, mcp_a).await;
    verify_host_decoration_staging_and_preservation(env, mcp_a, claim_reply).await;
    verify_non_blocking_accidental_output_warnings();
}

async fn verify_server_baseline_on_claim_and_resume(env: &Pass34Env, mcp_a: &mut Mcp) -> Value {
    let task = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    let claim_raw = env.raw_call(mcp_a, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_1, "phase": "implementation",
        "expected_revision": task["revision"]
    })).await;
    assert_ne!(claim_raw["isError"], true, "{claim_raw}");
    let sc = &claim_raw["structuredContent"];
    let att_id = sc["data"]["id"].as_str().unwrap();
    assert_baseline_fields(&sc["data"]["evidence_workspace"], TASK_1, Some(att_id));

    let resumed = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert_baseline_fields(&resumed["evidence_workspace"], TASK_1, Some(att_id));
    json!({"jsonrpc": "2.0", "id": 1, "result": claim_raw})
}

fn assert_baseline_fields(ew: &Value, task_id: &str, attempt_id: Option<&str>) {
    assert_eq!(ew["status"], "host_required");
    assert_eq!(ew["task_id"], task_id);
    assert_eq!(ew["attempt_id"].as_str(), attempt_id);
    assert!(ew["evidence_dir"].is_null() && ew["scratch_dir"].is_null());
    assert_eq!(ew["outside_tracked_sources"], true);
    assert_eq!(ew["managed_text_route"], json!({"tool": "attachment_add", "source_kind": "report_text", "max_bytes": 65536}));
    assert_eq!(ew["managed_upload_limit_bytes"], 524_288_000_u64);
    assert_eq!(ew["auto_delete_on_session_end"], false);
    assert_eq!(ew["retirement_policy"], "trash_only_after_verified_upload");
    let cap = ew["capability_limit"].as_str().unwrap();
    assert!(cap.contains("report_text") && cap.contains("65,536"), "{cap}");
}

async fn verify_host_decoration_staging_and_preservation(
    env: &Pass34Env, mcp_a: &mut Mcp, mut claim_rpc: Value,
) {
    let base_tmp = TempRoot::new("host-tmp");
    let tracked_ws = TempRoot::new("tracked-repo");
    let source: Arc<dyn SourceCapture> = Arc::new(LocalEvidenceSource {
        base_tmp: base_tmp.0.clone(),
        tracked_ws: tracked_ws.0.clone(),
    });
    decorate_evidence_workspace(&mut claim_rpc, Some(&source)).await;

    let ew = &claim_rpc["result"]["structuredContent"]["data"]["evidence_workspace"];
    let att_id = claim_rpc["result"]["structuredContent"]["data"]["id"].as_str().unwrap().to_owned();
    let tok = claim_rpc["result"]["structuredContent"]["data"]["claim_token"].as_str().unwrap().to_owned();
    assert_eq!((&ew["status"], &ew["outside_tracked_sources"], &ew["capability_limit"]), (&json!("available"), &json!(true), &Value::Null));

    let ev_dir = PathBuf::from(ew["evidence_dir"].as_str().unwrap());
    let sc_dir = PathBuf::from(ew["scratch_dir"].as_str().unwrap());
    assert_eq!(fs::metadata(&ev_dir).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&sc_dir).unwrap().permissions().mode() & 0o777, 0o700);
    assert!(!ev_dir.starts_with(&tracked_ws.0) && !sc_dir.starts_with(&tracked_ws.0));

    let ev_file = ev_dir.join("run-report.txt");
    let sc_file = sc_dir.join("scratch.log");
    fs::write(&ev_file, b"verified attempt evidence bytes").unwrap();
    fs::write(&sc_file, b"disposable scratch bytes").unwrap();

    assert_stage_evidence_and_refuse_scratch(&source, &att_id, &sc_file).await;
    let ev_bytes = fs::read(&ev_file).unwrap();
    env.upload_attachment(&env.worker_a, mcp_a, TASK_1, ("run-report.txt", &ev_bytes, None)).await;
    assert!(ev_file.exists(), "original in evidence_dir must remain after upload");

    let t = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    env.ok(mcp_a, "work_release", json!({
        "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
        "expected_revision": t["revision"], "reason": "Verify preservation after session end"
    })).await;
    let temp_mcp = env.mcp(&env.worker_a);
    drop(temp_mcp);
    assert!(ev_file.exists() && sc_file.exists(), "originals must not auto-delete on session end");
}

async fn assert_stage_evidence_and_refuse_scratch(
    source: &Arc<dyn SourceCapture>, att_id: &str, sc_file: &Path,
) {
    let ok_args = json!({
        "project_id": PROJECT, "task_id": TASK_1,
        "source": {"kind": "attempt_evidence", "task_id": TASK_1, "attempt_id": att_id, "path": "run-report.txt"}
    });
    let mut input = LocalInput::new(Asset::Attachment, ok_args.as_object().unwrap().clone()).ok().unwrap();
    let (_, size, digest) = input.prepare(Asset::Attachment, source, Instant::now() + Duration::from_secs(10)).await.ok().unwrap();
    assert_eq!(size, 31);
    assert_eq!(digest, Digest::hash(b"verified attempt evidence bytes"));

    let mut rel_scratch = json!({
        "project_id": PROJECT, "task_id": TASK_1,
        "source": {"kind": "attempt_evidence", "task_id": TASK_1, "attempt_id": att_id, "path": "scratch/scratch.log"}
    }).as_object().unwrap().clone();
    assert!(matches!(take_source_wire(&mut rel_scratch, true), Err(AssetWireError::Detailed { code: "SCRATCH_EVIDENCE_REFUSED", .. })));

    let mut abs_scratch = json!({
        "project_id": PROJECT, "task_id": TASK_1, "path": sc_file.to_string_lossy()
    }).as_object().unwrap().clone();
    assert!(matches!(take_source_wire(&mut abs_scratch, true), Err(AssetWireError::Detailed { code: "SCRATCH_EVIDENCE_REFUSED", .. })));
}

fn verify_non_blocking_accidental_output_warnings() {
    let mut reply = json!({"command_outcome": "succeeded", "data": {"capture_id": "cap-325"}});
    let upload_details = json!({
        "warnings": [
            {"code": "ACCIDENTAL_TICKET_OUTPUT", "path": "qa-report.md", "guidance": "Keep ticket reports in evidence_dir."},
            {"code": "ACCIDENTAL_TICKET_OUTPUT", "path": "tmp/trace.log", "guidance": "Keep logs in evidence_dir."}
        ]
    });
    attach_source_warnings(&mut reply, &upload_details);
    assert_eq!(reply["command_outcome"], "succeeded");
    let warnings = reply["data"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2);
    assert_eq!(warnings[0]["code"], "ACCIDENTAL_TICKET_OUTPUT");
    assert_eq!(warnings[1]["path"], "tmp/trace.log");

    let mut clean_reply = json!({"command_outcome": "succeeded", "data": {"capture_id": "cap-clean"}});
    attach_source_warnings(&mut clean_reply, &json!({"warnings": []}));
    assert!(clean_reply["data"].get("warnings").is_none());
}
