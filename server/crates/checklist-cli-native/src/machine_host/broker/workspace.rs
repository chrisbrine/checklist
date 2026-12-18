mod stage;

use checklist_cli_capture::{evidence_ops::{MacEvidenceInfo, MacWorkspaceCore}, evidence_workspace::sanitize_segment};
use checklist_cli_host::shim::supervised::verify_host_thread;
use checklist_client::commands::{BrokerBinding, mcp::channel::{SourceCapture, StagedFile}};
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
use tokio::{net::unix::UCred, sync::Notify, time::Instant};

pub(crate) use stage::run as stage_workspace;

struct Workspace(MacWorkspaceCore, Arc<Notify>);

pub(crate) fn open(
    path: &str, binding: &BrokerBinding, peer: UCred, revoked: Arc<Notify>,
) -> io::Result<Option<Arc<dyn SourceCapture>>> {
    Ok(Some(Arc::new(Workspace(MacWorkspaceCore::open(path, binding, (peer.uid(), peer.gid()))?, revoked))))
}

impl SourceCapture for Workspace {
    fn broker_attachment_reads(&self) -> bool { self.0.broker_attachment_reads() }
    fn verify_native_request(&self, method: &str, frame: &[u8]) -> io::Result<()> {
        self.0.verify_native_request(method, frame, verify_host_thread)
    }
    fn git_capture_available(&self) -> bool { false }
    fn verify_launch(&self) -> io::Result<()> { self.0.verify_launch(|| self.1.notify_one()) }
    fn stage_file(&self, path: &str, limit: u64, deadline: Instant) -> io::Result<(StagedFile, u64, String)> {
        let req = self.request(path, limit, deadline, stage::Op::Stage);
        self.0.with_stage_lock(|| self.1.notify_one(), || stage::invoke(&req)).map(|(f, s, h)| (f.into(), s, h))
    }
    fn evidence_workspace_info(&self, task_id: &str, attempt_id: Option<&str>) -> Option<Value> {
        let info = self.0.prepare_evidence_info(task_id, attempt_id, |base, task_id, attempt_id| {
            let op = stage::Op::EvidenceInit { base, task_id, attempt_id };
            let (_, v) = self.run_op("", 0, Instant::now() + Duration::from_secs(10), op)?;
            Ok((v["evidence_dir"].as_str().unwrap_or_default().into(), v["scratch_dir"].as_str().unwrap_or_default().into()))
        });
        let (status, task, aid, ev, sc, limit) = match info {
            MacEvidenceInfo::Available { task_id, attempt_id, evidence_dir, scratch_dir } =>
                ("available", task_id, Some(attempt_id), Some(evidence_dir), Some(scratch_dir), None),
            MacEvidenceInfo::Unavailable { task_id, attempt_id, reason } =>
                ("unavailable", task_id, attempt_id, None, None, Some(reason)),
        };
        Some(json!({
            "status": status, "task_id": task, "attempt_id": aid, "evidence_dir": ev, "scratch_dir": sc,
            "outside_tracked_sources": true, "external_reference_supported": true, "capability_limit": limit,
        }))
    }
    fn stage_evidence_file(
        &self, (task_id, attempt_id): (&str, &str), path: &str, limit: u64, deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let (task, aid) = (sanitize_segment(task_id)?, sanitize_segment(attempt_id)?);
        let op = stage::Op::EvidenceStage { base: self.0.evidence_base(), task_id: task.into(), attempt_id: aid.into() };
        let (file, val) = self.run_op(path, limit, deadline, op)?;
        MacWorkspaceCore::verify_evidence_staged(file, val["size"].as_u64(), val["sha256"].as_str(), limit)
    }
    fn hash_workspace_file(&self, path: &str, deadline: Instant) -> io::Result<Value> {
        self.run_op(path, 0, deadline, stage::Op::Hash).map(|(_, val)| val)
    }
    fn inspect_workspace_file(&self, request: &Value, deadline: Instant) -> io::Result<(Option<StagedFile>, Value)> {
        let invalid = || io::Error::other("INVALID_INPUT");
        let rel = request["relative_path"].as_str().ok_or_else(invalid)?;
        let expected_size = request["expected_size"].as_u64().ok_or_else(invalid)?;
        let expected_sha256 = request["expected_sha256"].as_str().ok_or_else(invalid)?.to_owned();
        let offset = request["offset"].as_u64().ok_or_else(invalid)?;
        let length = MacWorkspaceCore::check_inspect_length(request["length"].as_u64())?;
        let (file, val) = self.run_op(rel, length, deadline, stage::Op::Inspect { expected_size, expected_sha256, offset, length })?;
        Ok((MacWorkspaceCore::finish_inspect_file(file, val["status"] == "verified", length)?, val))
    }
}

impl Workspace {
    fn request(&self, path: &str, limit: u64, deadline: Instant, op: stage::Op) -> stage::Request {
        let budget = deadline.saturating_duration_since(Instant::now());
        stage::Request {
            user: self.0.user(), workspace: self.0.path().to_path_buf(), binding: self.0.binding().clone(),
            path: path.into(), limit, budget_ms: u64::try_from(budget.as_millis()).unwrap_or(u64::MAX), op,
        }
    }
    fn run_op(&self, path: &str, limit: u64, deadline: Instant, op: stage::Op) -> io::Result<(std::fs::File, Value)> {
        let req = self.request(path, limit, deadline, op);
        self.0.with_stage_lock(|| self.1.notify_one(), || stage::invoke_op(&req))
    }
}
