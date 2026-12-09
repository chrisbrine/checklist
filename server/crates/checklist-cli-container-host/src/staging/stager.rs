//! The root side: pin the provider, open its workspace and run the helper.

use super::{helper, refused, selector};
use crate::{
    contained,
    procfs::{Process, Stat},
};
use checklist_client::commands::mcp::channel::SourceCapture;
use std::{
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::PathBuf,
    sync::Mutex,
};
use tokio::time::Instant;

/// Stages files from the approved workspace of one admitted provider process.
pub(crate) struct Stager {
    proc: PathBuf,
    provider: (i32, Stat),
    workspace: String,
    identity: (u64, u64),
    user: (u32, u32),
    staging: Mutex<()>,
}

impl Stager {
    /// `provider` is the admitted provider PID and its pinned `stat`; `workspace` is its
    /// approved workspace root (a path inside the container) and the device and inode that
    /// admission matched. Each stage opens that path again and refuses another directory.
    /// The provider's real user and group at this moment become the only identity that
    /// the helper reads as.
    pub(crate) fn new(
        proc: PathBuf,
        provider: (i32, Stat),
        (workspace, identity): (&str, (u64, u64)),
    ) -> io::Result<Self> {
        let mut stager = Self {
            proc,
            provider,
            workspace: workspace.to_owned(),
            identity,
            user: (0, 0),
            staging: Mutex::new(()),
        };
        stager.user = stager.live_user()?;
        Ok(stager)
    }

    /// The provider process, if it still has the admitted start time (no PID reuse).
    fn process(&self) -> io::Result<Process> {
        let process = Process::new(&self.proc, self.provider.0);
        if process.stat()?.start != self.provider.1.start {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        Ok(process)
    }

    fn live_user(&self) -> io::Result<(u32, u32)> {
        let process = self.process()?;
        let user = (process.uid()?, process.gid()?);
        self.process()?;
        if user.0 == 0 || user.1 == 0 {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        Ok(user)
    }

    /// The workspace directory inside the provider's root. The start time is the same
    /// before and after the open, so the root was the admitted provider's root. A
    /// directory with another device or inode than the admitted one is `ROOT_MISMATCH`
    /// (as for the native workspace binding).
    fn open_workspace(&self) -> io::Result<OwnedFd> {
        let process = self.process()?;
        let workspace = contained::open_dir(&process.root(), &self.workspace)
            .map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
        self.process()?;
        let workspace = File::from(workspace);
        let seen = workspace.metadata()?;
        if (seen.dev(), seen.ino()) != self.identity {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(workspace.into())
    }
}

impl SourceCapture for Stager {
    fn git_capture_available(&self) -> bool {
        false
    }

    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(File, u64, String)> {
        let _staging = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        let relative = selector(&self.workspace, path)?;
        if self.live_user()? != self.user {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        let workspace = self.open_workspace()?;
        let budget = deadline.saturating_duration_since(Instant::now());
        let request = helper::Request {
            user: self.user,
            path: relative,
            limit,
            budget_ms: u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
        };
        let staged = helper::invoke(&request, &workspace)?;
        self.process()?;
        Ok(staged)
    }
}

#[cfg(test)]
mod tests;
