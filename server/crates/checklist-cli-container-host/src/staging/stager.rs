//! The root side: pin the provider, open its workspace and run the helper.

use super::{helper, host_path, refused, selector};
use crate::{
    contained,
    conversation::codex_workspace::SharedHost,
    machine::MachineStore,
    procfs::{Process, Stat},
    service::Channel,
};
use checklist_cli_capture::file_scopes;
use checklist_client::commands::mcp::channel::{
    FileScopeCommand, FileScopeReport, RequestedFile, SignedFileScopes, SourceCapture, StagedFile,
};
use serde_json::Value;
use std::{
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use tokio::time::Instant;
use uuid::Uuid;

mod availability;
use availability::check_host;

const ATTACHMENT_DIR: &str = "/tmp/checklist-attachments";

/// Stages files from the approved workspace of one admitted provider process.
pub(crate) struct Stager {
    proc: PathBuf,
    provider: (i32, Stat),
    container: String,
    workspace: String,
    identity: (u64, u64),
    user: (u32, u32),
    staging: Mutex<()>,
    store: Arc<MachineStore>,
    thread: Option<(SharedHost, Uuid)>,
    // A detached stage must not keep the admitted channel descriptors open.
    channel: Weak<Channel>,
}

impl Stager {
    /// `provider` is the admitted provider PID and its pinned `stat`; `container` is its
    /// live container's name; `workspace` is its approved workspace root (a path inside
    /// the container) and the device and inode that admission matched. Each stage opens that path again and refuses another directory.
    /// `user` is the host-approved UID and GID from configuration.
    pub(crate) fn new(
        proc: PathBuf,
        provider: (i32, Stat),
        container: &str,
        (workspace, identity): (&str, (u64, u64)),
        user: (u32, u32),
        store: Arc<MachineStore>,
    ) -> io::Result<Self> {
        let stager = Self {
            proc,
            provider,
            container: container.to_owned(),
            workspace: workspace.to_owned(),
            identity,
            user,
            staging: Mutex::new(()),
            store,
            thread: None,
            channel: Weak::new(),
        };
        stager.check_user()?;
        Ok(stager)
    }

    pub(crate) fn host_can_capture() -> bool {
        check_host().is_ok()
    }

    pub(crate) fn with_channel(
        mut self,
        channel: &Arc<Channel>,
        host: Option<SharedHost>,
        thread: Uuid,
    ) -> Self {
        self.channel = Arc::downgrade(channel);
        self.thread = host.map(|host| (host, thread));
        self
    }

    fn check_thread(&self) -> io::Result<()> {
        if let Some((host, thread)) = &self.thread {
            host.check(*thread, &self.workspace, self.identity)
                .map_err(|refusal| refused(refusal.code()))?;
        }
        Ok(())
    }

    /// The provider process, if it still has the admitted start time (no PID reuse).
    fn process(&self) -> io::Result<Process> {
        let process = Process::new(&self.proc, self.provider.0);
        if process.stat()?.start != self.provider.1.start {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        Ok(process)
    }

    fn check_user(&self) -> io::Result<()> {
        let process = self.process()?;
        if self.user.0 == 0 || self.user.1 == 0 || !process.has_user(self.user)? {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        self.process().map(|_| ())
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

    fn open_tmp(&self) -> io::Result<OwnedFd> {
        let process = self.process()?;
        let dir = contained::open_dir(&process.root(), "/tmp")
            .map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
        self.process()?;
        Ok(dir)
    }

    /// One stage at a time on this channel, for the same live provider user.
    fn begin(&self) -> io::Result<MutexGuard<'_, ()>> {
        let staging = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        self.check_user()?;
        self.check_thread()?;
        Ok(staging)
    }
}

fn budget_ms(deadline: Instant) -> u64 {
    let budget = deadline.saturating_duration_since(Instant::now());
    u64::try_from(budget.as_millis()).unwrap_or(u64::MAX)
}

impl SourceCapture for Stager {
    fn broker_attachment_reads(&self) -> bool {
        true
    }

    fn verify_attachment_workspace(&self) -> io::Result<()> {
        self.verify_capture()?;
        self.check_user()?;
        self.open_workspace().map(|_| ())
    }

    fn attachment_file(
        &self,
        length: u64,
        deadline: Instant,
    ) -> io::Result<(tokio::net::UnixStream, String)> {
        let _staging = self.begin()?;
        let _workspace = self.open_workspace()?;
        let tmp = self.open_tmp()?;
        let (stream, name) =
            helper::open_attachment(&tmp, self.user, length, budget_ms(deadline))?;
        Ok((stream, format!("{ATTACHMENT_DIR}/{name}")))
    }

    fn git_capture_available(&self) -> bool {
        Self::host_can_capture()
    }

    fn verify_capture(&self) -> io::Result<()> {
        let channel = self
            .channel
            .upgrade()
            .ok_or_else(|| refused("FILE_ACCESS_REQUIRED"))?;
        channel.recheck().map_err(|error| refused(error.code()))?;
        self.check_thread()
    }

    /// Capture the workspace through its host path. The helper does all Git work and
    /// all reads as the provider's user; root checks the workspace identity again after.
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(StagedFile, Value)> {
        let reservation = helper::reserve_source()?;
        let _staging = self.begin()?;
        check_host()?;
        let contained = self.open_workspace()?;
        let (path, host) =
            host_path::resolve(&self.container, &self.workspace, &contained, self.identity)?;
        check_owner(&host, self.user.0)?;
        let request = helper::SourceRequest {
            user: self.user,
            workspace_path: path,
            pin: self.identity,
            additional_paths: paths.to_vec(),
            budget_ms: budget_ms(deadline),
        };
        let (file, capture) = helper::invoke_source(request, reservation)?;
        self.check_user()?;
        self.open_workspace()?;
        check_owner(&host, self.user.0)?;
        self.check_thread()?;
        Ok((
            file,
            serde_json::to_value(capture).map_err(io::Error::other)?,
        ))
    }

    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value> {
        self.check_thread()?;
        self.store
            .source_signer()?
            .registration(project, command, proof, report)
    }

    fn prove_file_scopes(
        &self,
        command: FileScopeCommand<'_>,
        files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        self.verify_capture()?;
        let _staging = self.begin()?;
        let contained = self.open_workspace()?;
        let (root, host) = host_path::resolve(&self.container, &self.workspace, &contained, self.identity)?;
        let mountinfo = self.process()?.root().with_file_name("mountinfo");
        let coordinates = file_scopes::resolve(
            file_scopes::Roots {
                host: &host, provider: &contained, host_path: &root,
                provider_path: &self.workspace, provider_mountinfo: &mountinfo,
            }, files, command.method == "batch_claim", command.deadline.into_std(),
        )?;
        self.verify_capture()?;
        self.open_workspace()?;
        if Instant::now() >= command.deadline {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        let report = FileScopeReport {
            binding: command.binding.clone(),
            root: coordinates.root, storage: coordinates.storage, files: coordinates.files,
        };
        self.store.source_signer()?.file_scopes(command, report)
    }

    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let _staging = self.begin()?;
        let relative = selector(&self.workspace, path)?;
        let workspace = self.open_workspace()?;
        let request = helper::Request {
            user: self.user,
            path: relative,
            limit: limit.min(helper::FILE_LIMIT),
            budget_ms: budget_ms(deadline),
        };
        let staged = helper::invoke(&request, &workspace)?;
        self.check_user()?;
        self.check_thread()?;
        Ok(staged)
    }
}

fn check_owner(root: &File, provider_uid: u32) -> io::Result<()> {
    if root.metadata()?.uid() != provider_uid {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
