pub mod failure;
pub mod selection;

use crate::StagedFile;
use checklist_domain::authority::{FileScopeBinding, RequestedFile, SignedFileScopes};
pub use checklist_domain::source_capture::{
    MAX_INCLUDE_PATHS, MAX_SOURCE_FILES, valid_source_path,
};
use serde_json::{Map, Value};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

pub struct FileScopeCommand<'a> {
    pub method: &'a str,
    pub project: &'a str,
    pub command: Uuid,
    pub admission: &'a str,
    pub arguments: &'a Map<String, Value>,
    pub binding: &'a FileScopeBinding,
    pub deadline: Instant,
}

impl FileScopeCommand<'_> {
    pub fn uses_frozen_scopes(&self) -> bool {
        matches!(
            self.method,
            "batch_claim" | "work_handoff_accept" | "work_child_accept"
        )
    }
}

/// Trusted file and Git access in the broker's proved local workspace.
pub trait SourceCapture: Send + Sync + 'static {
    /// A binding can require the host to consume its attachment leases.
    fn broker_attachment_reads(&self) -> bool {
        false
    }
    fn verify_attachment_workspace(&self) -> io::Result<()> {
        self.verify_capture()
    }
    /// Accept exactly `length` bytes and then one commit byte. Publish only on commit,
    /// and then acknowledge with one byte. Dropping the socket abandons the file.
    #[cfg(unix)]
    fn attachment_file(
        &self,
        _length: u64,
        _deadline: Instant,
    ) -> io::Result<(tokio::net::UnixStream, String)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    fn git_capture_available(&self) -> bool {
        true
    }
    fn stage(&self, _paths: &[String], _deadline: Instant) -> io::Result<(StagedFile, Value)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    fn stage_scoped(
        &self,
        include_paths: &[String],
        additional_paths: &[String],
        deadline: Instant,
    ) -> io::Result<(StagedFile, Value)> {
        if include_paths.is_empty() {
            self.stage(additional_paths, deadline)
        } else {
            Err(io::Error::other("UNSUPPORTED_CAPABILITY"))
        }
    }
    /// Additional local workspace check when the supervisor callback cannot
    /// perform it. The callback always verifies the pinned native binding.
    fn verify_launch(&self) -> io::Result<()> {
        Ok(())
    }
    /// Verify the native binding of an operation after its MCP request returns.
    fn verify_capture(&self) -> io::Result<()> {
        self.verify_launch()
    }
    /// Verify any host-authored metadata needed by this native channel.
    fn verify_native_request(&self, _method: &str, _frame: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn sign(
        &self,
        _project: &str,
        _command: Uuid,
        _proof: &str,
        _report: Value,
    ) -> io::Result<Value> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    fn prove_file_scopes(
        &self,
        _command: FileScopeCommand<'_>,
        _files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    fn stage_file(
        &self,
        _path: &str,
        _limit: u64,
        _deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    /// Prepare and describe this attempt's host-local evidence and scratch directories.
    fn evidence_workspace_info(&self, _task_id: &str, _attempt_id: Option<&str>) -> Option<Value> {
        None
    }
    /// Stage one regular file inside this attempt's `evidence_dir` (never `scratch_dir`).
    fn stage_evidence_file(
        &self,
        _attempt: (&str, &str),
        _path: &str,
        _limit: u64,
        _deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    /// Stream-hash one authorized workspace file without copying it or applying the 500 MiB upload cap.
    fn hash_workspace_file(&self, _path: &str, _deadline: Instant) -> io::Result<Value> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    /// Verify full-file exact digest and return the requested range of an external workspace reference.
    fn inspect_workspace_file(
        &self,
        _request: &Value,
        _deadline: Instant,
    ) -> io::Result<(Option<StagedFile>, Value)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
}

pub struct ChannelOptions<'a> {
    pub verified_workspace: Option<&'a str>,
    pub source: Option<Arc<dyn SourceCapture>>,
}

pub async fn decorate_evidence_workspace(
    reply: &mut Value,
    source: Option<&Arc<dyn SourceCapture>>,
) {
    use checklist_domain::evidence_wire::client::{
        apply_evidence_workspace_updates, extract_evidence_workspace_target,
    };
    let Some(source) = source.cloned() else { return; };
    let Some((task_id, attempt_id)) = extract_evidence_workspace_target(reply) else { return; };
    let info = tokio::task::spawn_blocking(move || {
        source.evidence_workspace_info(&task_id, attempt_id.as_deref())
    })
    .await
    .ok()
    .flatten();
    if let Some(Value::Object(updates)) = info {
        apply_evidence_workspace_updates(reply, updates);
    }
}
