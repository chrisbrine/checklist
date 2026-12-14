pub mod failure;
pub mod selection;

use crate::StagedFile;
use checklist_domain::authority::{FileScopeBinding, RequestedFile, SignedFileScopes};
use serde_json::{Map, Value};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

/// Lexical rules shared by the broker and the descriptor-based capture helper.
pub fn valid_source_path(path: &str) -> bool {
    !(path.is_empty()
        || path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git")))
}

pub const MAX_SOURCE_FILES: usize = 50_000;

pub struct FileScopeCommand<'a> {
    pub method: &'a str,
    pub project: &'a str,
    pub command: Uuid,
    pub admission: &'a str,
    pub arguments: &'a Map<String, Value>,
    pub binding: &'a FileScopeBinding,
    pub deadline: Instant,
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
}

pub struct ChannelOptions<'a> {
    pub verified_workspace: Option<&'a str>,
    pub source: Option<Arc<dyn SourceCapture>>,
}
