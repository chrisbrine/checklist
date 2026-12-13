mod stage;

use checklist_cli_capture::BoundWorkspace;
use checklist_cli_host::shim::supervised::verify_host_thread;
use checklist_client::commands::{
    BrokerBinding,
    mcp::channel::{SourceCapture, StagedFile},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{net::unix::UCred, sync::Notify, time::Instant};

pub(crate) use stage::run as stage_workspace;

struct Workspace {
    root: BoundWorkspace,
    path: PathBuf,
    binding: BrokerBinding,
    user: (u32, u32),
    staging: Mutex<()>,
    revoked: Arc<Notify>,
}

pub(crate) fn open(
    path: &str,
    binding: &BrokerBinding,
    peer: UCred,
    revoked: Arc<Notify>,
) -> io::Result<Option<Arc<dyn SourceCapture>>> {
    if peer.uid() == 0 || peer.gid() == 0 {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(Some(Arc::new(Workspace {
        root: BoundWorkspace::from_observed_root(Path::new(path), binding)?,
        path: path.into(),
        binding: binding.clone(),
        user: (peer.uid(), peer.gid()),
        staging: Mutex::new(()),
        revoked,
    })))
}

impl SourceCapture for Workspace {
    fn broker_attachment_reads(&self) -> bool {
        matches!(
            self.binding.binding_scope.as_str(),
            "claude_mac" | "codex_mac" | "gemini_mac"
        )
    }

    fn verify_native_request(&self, method: &str, frame: &[u8]) -> io::Result<()> {
        if matches!(
            self.binding.binding_scope.as_str(),
            "codex_cli" | "codex_mac"
        ) {
            verify_host_thread(method, &self.binding.conversation, frame)?;
        }
        Ok(())
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn verify_launch(&self) -> io::Result<()> {
        let result = self.root.verify();
        if result.is_err() {
            self.revoked.notify_one();
        }
        result
    }

    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let _staging = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        self.verify_launch()?;
        let budget = deadline.saturating_duration_since(Instant::now());
        let request = stage::Request {
            user: self.user,
            workspace: self.path.clone(),
            binding: self.binding.clone(),
            path: path.into(),
            limit,
            budget_ms: u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
        };
        let result = stage::invoke(&request);
        self.verify_launch()?;
        result.map(|(file, size, sha256)| (file.into(), size, sha256))
    }
}
