//! macOS bound workspace core state and evidence-staging checks.

use super::macos::{MacEvidenceInfo, mac_refused};
use crate::{
    BoundWorkspace,
    evidence_workspace::{MAX_INSPECT_RANGE_BYTES, validate_evidence_target},
};
use checklist_client::commands::{BrokerBinding, mcp::channel::StagedFile};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub struct MacWorkspaceCore {
    root: BoundWorkspace,
    path: PathBuf,
    binding: BrokerBinding,
    user: (u32, u32),
    staging: Mutex<()>,
}

impl MacWorkspaceCore {
    pub fn open(path: &str, binding: &BrokerBinding, user: (u32, u32)) -> io::Result<Self> {
        if user.0 == 0 || user.1 == 0 { return Err(mac_refused()); }
        Ok(Self {
            root: BoundWorkspace::from_observed_root(Path::new(path), binding)?,
            path: path.into(), binding: binding.clone(), user, staging: Mutex::new(()),
        })
    }

    pub fn broker_attachment_reads(&self) -> bool {
        matches!(self.binding.binding_scope.as_str(), "claude_mac" | "codex_mac" | "gemini_mac")
    }

    pub fn verify_native_request(
        &self, method: &str, frame: &[u8], verify_codex: fn(&str, &str, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if matches!(self.binding.binding_scope.as_str(), "codex_cli" | "codex_mac") {
            verify_codex(method, &self.binding.conversation, frame)?;
        }
        Ok(())
    }

    pub fn verify_launch(&self, on_err: impl FnOnce()) -> io::Result<()> {
        let result = self.root.verify();
        if result.is_err() { on_err(); }
        result
    }

    pub fn with_stage_lock<T>(&self, on_err: impl Fn(), f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let _staging = self.staging.try_lock().map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        self.verify_launch(&on_err)?;
        let res = f();
        self.verify_launch(&on_err)?;
        res
    }

    pub fn user(&self) -> (u32, u32) { self.user }
    pub fn path(&self) -> &Path { &self.path }
    pub fn binding(&self) -> &BrokerBinding { &self.binding }
    pub fn evidence_base(&self) -> PathBuf { PathBuf::from(format!("/private/tmp/checklist-user-{}", self.user.0)) }

    pub fn prepare_evidence_info(
        &self,
        task_id: &str,
        attempt_id: Option<&str>,
        init: impl FnOnce(PathBuf, String, String) -> io::Result<(String, String)>,
    ) -> MacEvidenceInfo {
        let base = self.evidence_base();
        match validate_evidence_target(task_id, attempt_id, &self.path, &base, |task, aid| {
            init(base.clone(), task.into(), aid.into())
        }) {
            Ok((task, aid, (evidence_dir, scratch_dir))) => MacEvidenceInfo::Available {
                task_id: task.into(), attempt_id: aid.into(), evidence_dir, scratch_dir,
            },
            Err(err) => MacEvidenceInfo::Unavailable {
                task_id: err.task_id.into(), attempt_id: err.attempt_id.map(str::to_owned), reason: err.reason,
            },
        }
    }

    pub fn verify_evidence_staged(
        file: File, size: Option<u64>, sha256: Option<&str>, limit: u64,
    ) -> io::Result<(StagedFile, u64, String)> {
        let (size, sha256) = (size.ok_or_else(mac_refused)?, sha256.ok_or_else(mac_refused)?.to_owned());
        if size > limit || file.metadata()?.len() != size { return Err(mac_refused()); }
        Ok((file.into(), size, sha256))
    }

    pub fn check_inspect_length(length: Option<u64>) -> io::Result<u64> {
        length.filter(|&l| l <= MAX_INSPECT_RANGE_BYTES).ok_or_else(|| io::Error::other("INVALID_INPUT"))
    }

    pub fn finish_inspect_file(file: File, verified: bool, length: u64) -> io::Result<Option<StagedFile>> {
        if !verified { return Ok(None); }
        if file.metadata()?.len() != length { return Err(mac_refused()); }
        Ok(Some(file.into()))
    }
}
