//! End-to-end PG 19 + MCP tests for CL-607 (external_reference over 500 MiB sparse files).

use super::harness::*;
use checklist_client_transport::{
    StagedFile,
    mcp::asset_input::{ExternalRefInput, inspect_external_ref_data},
    source::{SourceCapture, failure::CaptureFailure},
};
use ring::digest::{Context, SHA256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicU64, Ordering}},
};
use tokio::time::{Duration, Instant};

const SPARSE_BYTES: u64 = 512 * 1024 * 1024;
const MARKER_OFFSET: u64 = 1024 * 1024;
const MARKER: &[u8] = b"CL607-SPARSE-MARKER-0123456789abcdef";

struct TempWs(PathBuf);

impl TempWs {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p34-cl607-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempWs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SparseWorkspaceSource {
    root: PathBuf,
    staging: PathBuf,
}

impl SparseWorkspaceSource {
    fn resolve_safe(&self, rel: &str) -> io::Result<PathBuf> {
        let bad = rel.is_empty() || rel.starts_with('/') || rel.contains(['\\', ':'])
            || rel.split('/').any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"));
        if bad {
            return Err(io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        let target = self.root.join(rel);
        let meta = fs::symlink_metadata(&target)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        if !meta.file_type().is_file() {
            return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
        }
        Ok(target)
    }
}

fn stream_hash_and_slice(
    mut file: File, range: Option<(u64, u64)>, mut out: Option<&mut File>,
) -> io::Result<(u64, String, Option<String>)> {
    let (mut full_ctx, mut range_ctx) = (Context::new(&SHA256), Context::new(&SHA256));
    let (mut buf, mut pos) = (vec![0_u8; 256 * 1024], 0_u64);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        full_ctx.update(chunk);
        if let Some((start, end)) = range {
            copy_overlap(pos, chunk, (start, end), &mut range_ctx, out.as_deref_mut())?;
        }
        pos += n as u64;
    }
    let full_hex = hex_lower(full_ctx.finish().as_ref());
    let range_hex = range.map(|_| hex_lower(range_ctx.finish().as_ref()));
    Ok((pos, full_hex, range_hex))
}

fn copy_overlap(
    pos: u64, chunk: &[u8], (start, end): (u64, u64),
    range_ctx: &mut Context, out: Option<&mut File>,
) -> io::Result<()> {
    let chunk_end = pos + chunk.len() as u64;
    if chunk_end <= start || pos >= end {
        return Ok(());
    }
    let lo = start.saturating_sub(pos) as usize;
    let hi = (end.min(chunk_end) - pos) as usize;
    range_ctx.update(&chunk[lo..hi]);
    if let Some(dst) = out {
        dst.write_all(&chunk[lo..hi])?;
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

impl SourceCapture for SparseWorkspaceSource {
    fn hash_workspace_file(&self, path: &str, _deadline: Instant) -> io::Result<Value> {
        let target = self.resolve_safe(path)?;
        let (size, sha256, _) = stream_hash_and_slice(File::open(&target)?, None, None)?;
        Ok(json!({"relative_path": path, "size": size, "sha256": sha256, "evidence_class": Value::Null}))
    }

    fn inspect_workspace_file(&self, request: &Value, _deadline: Instant) -> io::Result<(Option<StagedFile>, Value)> {
        let rel = request["relative_path"].as_str().unwrap_or_default();
        let target = match self.resolve_safe(rel) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok((None, json!({"status": "missing", "relative_path": rel})));
            }
            Err(e) => return Err(e),
        };
        let (exp_sz, exp_sha) = (request["expected_size"].as_u64().unwrap(), request["expected_sha256"].as_str().unwrap());
        let (off, len) = (request["offset"].as_u64().unwrap(), request["length"].as_u64().unwrap());
        let tmp = self.staging.join(format!("insp-{}.bin", uuid::Uuid::new_v4()));
        let mut dst = OpenOptions::new().read(true).write(true).create_new(true).open(&tmp)?;
        let (actual_sz, actual_sha, range_sha) = stream_hash_and_slice(File::open(&target)?, Some((off, off + len)), Some(&mut dst))?;
        let _ = fs::remove_file(&tmp);
        if actual_sz != exp_sz || actual_sha != exp_sha {
            return Ok((None, json!({"status": "changed", "relative_path": rel, "actual_size": actual_sz, "actual_sha256": actual_sha})));
        }
        dst.rewind()?;
        let permit = std::sync::Arc::new(tokio::sync::Semaphore::new(1)).try_acquire_owned().unwrap();
        Ok((Some(StagedFile::new(dst, permit)), json!({"status": "verified", "relative_path": rel, "size": actual_sz, "sha256": actual_sha, "offset": off, "length": len, "range_sha256": range_sha.unwrap()})))
    }
}

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, _mcp_b: &mut Mcp) {
    let ws = TempWs::new("repo");
    let staging = TempWs::new("stage");
    let big_path = create_sparse_artifact(&ws.0);
    let source: Arc<dyn SourceCapture> = Arc::new(SparseWorkspaceSource { root: ws.0.clone(), staging: staging.0.clone() });
    let root_fp = Digest::hash(b"approved-root").to_string();

    let (att_id, expected_sha) = admit_and_inspect_sparse(env, mcp_a, &source, &root_fp).await;
    verify_update_and_retention_untouched(env, mcp_a, &source, &root_fp, &big_path).await;
    verify_path_scope_and_grant_refusals(env, mcp_a, &source, &ws.0, (&root_fp, &att_id)).await;
    verify_changed_and_missing_refusals(env, mcp_a, &source, (&att_id, &expected_sha, &root_fp), &big_path).await;
}

fn create_sparse_artifact(ws: &Path) -> PathBuf {
    let dist = ws.join("dist");
    fs::create_dir_all(&dist).unwrap();
    let path = dist.join("big-artifact.bin");
    let mut f = File::create(&path).unwrap();
    f.set_len(SPARSE_BYTES).unwrap();
    f.seek(SeekFrom::Start(MARKER_OFFSET)).unwrap();
    f.write_all(MARKER).unwrap();
    f.flush().unwrap();
    path
}

async fn admit_and_inspect_sparse(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>, root_fp: &str,
) -> (String, String) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let raw = json!({
        "project_id": PROJECT, "task_id": TASK_1, "mode": "external_reference",
        "path": "dist/big-artifact.bin", "description": "512 MiB sparse build output"
    });
    let input = ExternalRefInput::new(raw.as_object().unwrap().clone()).ok().unwrap();
    let wire_args = input.stage_hash(source, (WS_ID, root_fp), deadline).await.ok().unwrap();

    let added = env.ok(mcp_a, "attachment_add", wire_args).await["data"].clone();
    let att_id = added["id"].as_str().unwrap().to_owned();
    let sha = added["sha256"].as_str().unwrap().to_owned();
    assert_eq!((&added["mode"], &added["size"], &added["workspace_reference"]["relative_path"]),
        (&json!("external_reference"), &json!(SPARSE_BYTES), &json!("dist/big-artifact.bin")));

    let meta = env.ok(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "metadata"
    })).await["data"].clone();
    assert_eq!((&meta["mode"], &meta["size"], &meta["sha256"]), (&json!("external_reference"), &json!(SPARSE_BYTES), &json!(sha)));
    assert_eq!(meta["workspace_reference"]["workspace_id"], WS_ID);

    let mut read_data = read_marker_range(env, mcp_a, &att_id).await;
    assert_sparse_range_inspection(source, (root_fp, &att_id), &mut read_data, deadline).await;
    (att_id, sha)
}

async fn read_marker_range(env: &Pass34Env, mcp_a: &mut Mcp, att_id: &str) -> Value {
    env.ok(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "original",
        "offset": MARKER_OFFSET, "length": MARKER.len() as u64
    })).await["data"].clone()
}

async fn assert_sparse_range_inspection(
    source: &Arc<dyn SourceCapture>, (root_fp, att_id): (&str, &str), read_data: &mut Value, deadline: Instant,
) {
    inspect_external_ref_data(source, (WS_ID, root_fp), read_data, deadline).await.ok().unwrap();
    assert_eq!(read_data["inspection_verified"], true);
    assert_eq!(read_data["content"]["encoding"], "utf-8");
    assert_eq!(read_data["content"]["text"], std::str::from_utf8(MARKER).unwrap());
    assert_eq!(read_data["content"]["sha256"], Digest::hash(MARKER).to_string());
    assert_eq!(read_data["inspection_proof"]["attachment_id"], att_id);
}

async fn verify_update_and_retention_untouched(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>, root_fp: &str, big_path: &Path,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let raw = json!({"project_id": PROJECT, "task_id": TASK_2, "mode": "external_reference", "path": "dist/big-artifact.bin"});
    let wire_args = ExternalRefInput::new(raw.as_object().unwrap().clone()).ok().unwrap()
        .stage_hash(source, (WS_ID, root_fp), deadline).await.ok().unwrap();
    let att_id = env.ok(mcp_a, "attachment_add", wire_args).await["data"]["id"].as_str().unwrap().to_owned();

    assert_external_ref_update_refused(env, mcp_a, &att_id).await;
    assert_external_ref_retention_untouched(env, mcp_a, big_path).await;
}

async fn assert_external_ref_update_refused(env: &Pass34Env, mcp_a: &mut Mcp, att_id: &str) {
    // Unauthorized cross-tenant caller must get FORBIDDEN (no existence/mode oracle).
    let mut mcp_beta = env.mcp(&env.worker_beta);
    let foreign_err = env.err(&mut mcp_beta, "attachment_update", json!({
        "project_id": PROJECT, "attachment_id": att_id, "action": "keep_original", "expected_revision": 1
    })).await;
    assert_eq!(foreign_err["error"]["code"], "FORBIDDEN", "{foreign_err}");

    for action in ["keep_original", "release_own_hold"] {
        let err = env.err(mcp_a, "attachment_update", json!({
            "project_id": PROJECT, "attachment_id": att_id, "action": action, "expected_revision": 1
        })).await;
        assert_eq!(err["error"]["code"], "INVALID_INPUT", "{action}: {err}");
        assert_eq!(err["error"]["details"]["reason"], "external_reference_unmanaged");
    }
}

async fn assert_external_ref_retention_untouched(env: &Pass34Env, mcp_a: &mut Mcp, big_path: &Path) {
    let obj_count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.objects WHERE project_id=$1 AND ticket_id=$2")
        .bind(PROJECT).bind(TASK_2).fetch_one(&env.fixture.pool).await.unwrap();
    assert_eq!(obj_count, 0, "external_reference must create zero managed objects rows");

    let admitted = env.ok(mcp_a, "attachment_cleanup_preview", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    let op = env.finish_operation(mcp_a, &admitted).await;
    let preview = op.get("data").unwrap_or(&op["result"]);
    assert_eq!((&preview["attachment_ids"], &preview["clean_bytes"]), (&json!([]), &json!(0)), "{op}");

    let t2 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    let archived = env.ok(mcp_a, "task_archive", json!({
        "project_id": PROJECT, "task_id": TASK_2, "action": "archive", "expected_revision": t2["revision"]
    })).await["data"].clone();
    assert_eq!(archived["cleaned_original_count"], 0);
    assert_eq!(fs::metadata(big_path).unwrap().len(), SPARSE_BYTES, "external original must remain intact on disk");
}

async fn verify_path_scope_and_grant_refusals(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>, ws: &Path, (root_fp, att_id): (&str, &str),
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    symlink("/etc/hosts", ws.join("dist/escape.bin")).unwrap();
    let sym_in = ExternalRefInput::new(json!({
        "project_id": PROJECT, "task_id": TASK_1, "mode": "external_reference", "path": "dist/escape.bin"
    }).as_object().unwrap().clone()).ok().unwrap();
    assert!(matches!(sym_in.stage_hash(source, (WS_ID, root_fp), deadline).await, Err(CaptureFailure::RefusedDetailed { code, .. }) if code == "SOURCE_PATH_OUTSIDE_SCOPE"));

    let sha = Digest::hash(b"dummy").to_string();
    for bad_rel in ["../outside.bin", ".git/config"] {
        let proof = Digest::hash(format!("checklist-extref-v1\0{WS_ID}\0{root_fp}\0{bad_rel}\05\0{sha}").as_bytes()).to_string();
        let err = env.err(mcp_a, "attachment_add", json!({
            "project_id": PROJECT, "task_id": TASK_1, "mode": "external_reference", "name": "bad.bin",
            "expected_sha256": sha,
            "source": {"kind": "workspace_reference", "relative_path": bad_rel, "size": 5, "sha256": sha,
                "workspace_id": WS_ID, "root_fingerprint": root_fp, "observed_at": "2026-12-17T00:00:00Z", "proof_digest": proof}
        })).await;
        assert_eq!(err["error"]["code"], "SOURCE_PATH_OUTSIDE_SCOPE");
    }

    let bad_ws_proof = Digest::hash(format!("checklist-extref-v1\0unapproved-ws\0{root_fp}\0dist/a.bin\05\0{sha}").as_bytes()).to_string();
    let no_grant = env.err(mcp_a, "attachment_add", json!({
        "project_id": PROJECT, "task_id": TASK_1, "mode": "external_reference", "name": "a.bin",
        "expected_sha256": sha,
        "source": {"kind": "workspace_reference", "relative_path": "dist/a.bin", "size": 5, "sha256": sha,
            "workspace_id": "unapproved-ws", "root_fingerprint": root_fp, "observed_at": "2026-12-17T00:00:00Z", "proof_digest": bad_ws_proof}
    })).await;
    assert_eq!(no_grant["error"]["code"], "FILE_ACCESS_REQUIRED");

    let mut mcp_beta = env.mcp(&env.worker_beta);
    let beta_err = env.err(&mut mcp_beta, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "original"
    })).await;
    assert_eq!(beta_err["error"]["code"], "FORBIDDEN");
}

async fn verify_changed_and_missing_refusals(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>,
    (att_id, expected_sha, root_fp): (&str, &str, &str), big_path: &Path,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut read_data = read_marker_range(env, mcp_a, att_id).await;

    verify_changed_external_ref(env, mcp_a, source, (att_id, root_fp), (&read_data, big_path, deadline)).await;
    verify_stale_submit_and_missing_ref(env, mcp_a, source, (att_id, expected_sha, root_fp), (&mut read_data, big_path, deadline)).await;
}

async fn verify_changed_external_ref(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>,
    (att_id, root_fp): (&str, &str), (read_data, big_path, deadline): (&Value, &Path, Instant),
) {
    let mut f = OpenOptions::new().write(true).open(big_path).unwrap();
    f.seek(SeekFrom::Start(MARKER_OFFSET)).unwrap();
    f.write_all(b"X").unwrap();
    f.flush().unwrap();
    let mut changed_copy = read_data.clone();
    assert!(matches!(
        inspect_external_ref_data(source, (WS_ID, root_fp), &mut changed_copy, deadline).await,
        Err(CaptureFailure::RefusedDetailed { code, .. }) if code == "EXTERNAL_REFERENCE_CHANGED"
    ));

    sqlx::query("UPDATE checklist.attachments SET availability='changed' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att_id).execute(&env.fixture.pool).await.unwrap();
    let srv_changed = env.err(mcp_a, "attachment_read", json!({
        "project_id": PROJECT, "attachment_id": att_id, "representation": "original"
    })).await;
    assert_eq!(srv_changed["error"]["code"], "EXTERNAL_REFERENCE_CHANGED");
}

async fn verify_stale_submit_and_missing_ref(
    env: &Pass34Env, mcp_a: &mut Mcp, source: &Arc<dyn SourceCapture>,
    (att_id, expected_sha, root_fp): (&str, &str, &str), (read_data, big_path, deadline): (&mut Value, &Path, Instant),
) {
    let (claim_id, tok, _) = env.claim_ticket(mcp_a, TASK_1).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    let sub_err = env.err(mcp_a, "work_submit", json!({
        "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": att_id, "sha256": expected_sha}], "checks": []},
        "acceptance_evidence": [{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": att_id, "sha256": expected_sha}]}]
    })).await;
    assert_eq!(sub_err["error"]["code"], "EVIDENCE_STALE");

    fs::remove_file(big_path).unwrap();
    assert!(matches!(
        inspect_external_ref_data(source, (WS_ID, root_fp), read_data, deadline).await,
        Err(CaptureFailure::RefusedDetailed { code, .. }) if code == "EXTERNAL_REFERENCE_UNAVAILABLE"
    ));
}
