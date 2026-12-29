//! The root side: pin the provider, open its workspace and run the helper.
use super::{helper, host_path, refused, selector};
use crate::contained;
use crate::conversation::codex_workspace::SharedHost;
use crate::machine::MachineStore;
use crate::procfs::{Process, Stat};
use crate::service::Channel;
use checklist_cli_capture::evidence_ops::{
    linux_evidence_init_op, linux_hash_op, linux_inspect_workspace_file, linux_stage_evidence_file,
};
use checklist_cli_capture::evidence_workspace::evidence_workspace_reply;
use checklist_cli_capture::file_scopes;
use checklist_client::commands::mcp::channel::{
    FileScopeCommand, FileScopeReport, RequestedFile, SignedFileScopes, SourceCapture, StagedFile,
};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::os::{fd::OwnedFd, unix::fs::MetadataExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use tokio::time::Instant;
use uuid::Uuid;

mod availability;
mod git;
use availability::check_host;
#[cfg(test)]
use git::check_owner;

const ATTACHMENT_DIR: &str = "/tmp/checklist-attachments";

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
    git_capture: bool,
    channel: Weak<Channel>,
}
impl Stager {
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
            git_capture: true,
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
        git_capture: bool,
    ) -> Self {
        self.git_capture = git_capture;
        self.channel = Arc::downgrade(channel);
        self.thread = host.map(|h| (h, thread));
        self
    }
    fn check_thread(&self) -> io::Result<()> {
        if let Some((host, thread)) = &self.thread {
            host.check(*thread).map_err(|r| refused(r.code()))?;
        }
        Ok(())
    }
    fn process(&self) -> io::Result<Process> {
        let p = Process::new(&self.proc, self.provider.0);
        (p.stat()?.start == self.provider.1.start)
            .then_some(p)
            .ok_or_else(|| refused("FILE_ACCESS_REQUIRED"))
    }
    fn check_user(&self) -> io::Result<()> {
        let p = self.process()?;
        if self.user.0 == 0 || self.user.1 == 0 || !p.has_user(self.user)? {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        self.process().map(|_| ())
    }
    fn open_workspace(&self) -> io::Result<OwnedFd> {
        let ws = File::from(self.open_dir(&self.workspace)?);
        let seen = ws.metadata()?;
        ((seen.dev(), seen.ino()) == self.identity)
            .then(|| ws.into())
            .ok_or_else(|| refused("ROOT_MISMATCH"))
    }
    fn open_dir(&self, path: &str) -> io::Result<OwnedFd> {
        let p = self.process()?;
        let dir =
            contained::open_dir(&p.root(), path).map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
        self.process()?;
        Ok(dir)
    }
    fn recheck<T>(&self, result: T) -> io::Result<T> {
        self.check_user()?;
        self.check_thread()?;
        Ok(result)
    }
    fn begin(&self) -> io::Result<MutexGuard<'_, ()>> {
        let g = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        self.recheck(g)
    }
}
fn budget_ms(deadline: Instant) -> u64 {
    let d = deadline.saturating_duration_since(Instant::now());
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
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
        len: u64,
        deadline: Instant,
    ) -> io::Result<(tokio::net::UnixStream, String)> {
        let (_s, _w, tmp) = (
            self.begin()?,
            self.open_workspace()?,
            self.open_dir("/tmp")?,
        );
        let (stream, name) = helper::open_attachment(&tmp, self.user, len, budget_ms(deadline))?;
        Ok((stream, format!("{ATTACHMENT_DIR}/{name}")))
    }
    fn git_capture_available(&self) -> bool {
        self.git_capture && Self::host_can_capture()
    }
    fn verify_capture(&self) -> io::Result<()> {
        let ch = self
            .channel
            .upgrade()
            .ok_or_else(|| refused("FILE_ACCESS_REQUIRED"))?;
        ch.recheck().map_err(|e| refused(e.code()))?;
        self.check_thread()
    }
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(StagedFile, Value)> {
        self.run_git_stage(&[], paths, deadline)
    }
    fn stage_scoped(
        &self,
        inc: &[String],
        ext: &[String],
        dl: Instant,
    ) -> io::Result<(StagedFile, Value)> {
        self.run_git_stage(inc, ext, dl)
    }
    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value> {
        self.check_thread()?;
        self.store
            .source_signer()?
            .registration(project, command, proof, report)
    }
    fn prove_file_scopes(
        &self,
        cmd: FileScopeCommand<'_>,
        files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        self.verify_capture()?;
        let (_s, contained, p) = (self.begin()?, self.open_workspace()?, self.process()?);
        let (root, host) = host_path::resolve(
            &self.container,
            &p,
            &self.workspace,
            &contained,
            self.identity,
        )?;
        let mountinfo = p.root().with_file_name("mountinfo");
        let roots = file_scopes::Roots {
            host: &host,
            provider: &contained,
            host_path: &root,
            provider_path: &self.workspace,
            provider_mountinfo: &mountinfo,
        };
        let coords = file_scopes::resolve(
            roots,
            files,
            cmd.uses_frozen_scopes(),
            cmd.deadline.into_std(),
        )?;
        self.verify_capture()?;
        self.open_workspace()?;
        if Instant::now() >= cmd.deadline {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        let report = FileScopeReport {
            binding: cmd.binding.clone(),
            root: coords.root,
            storage: coords.storage,
            files: coords.files,
        };
        self.store.source_signer()?.file_scopes(cmd, report)
    }
    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        dl: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let (_s, path, ws) = (
            self.begin()?,
            selector(&self.workspace, path)?,
            self.open_workspace()?,
        );
        let req = helper::Request {
            user: self.user,
            path,
            limit: limit.min(helper::FILE_LIMIT),
            budget_ms: budget_ms(dl),
        };
        self.recheck(helper::invoke(&req, &ws)?)
    }
    fn evidence_workspace_info(&self, task_id: &str, attempt_id: Option<&str>) -> Option<Value> {
        Some(evidence_workspace_reply(
            task_id,
            attempt_id,
            "/tmp",
            &self.workspace,
            |t, a| {
                let (_g, tmp) = (self.begin()?, self.open_dir("/tmp")?);
                helper::invoke_op(&tmp, self.user, linux_evidence_init_op(t, a), 10_000).map(|_| ())
            },
        ))
    }
    fn stage_evidence_file(
        &self,
        att: (&str, &str),
        path: &str,
        lim: u64,
        dl: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let run = |op| {
            let (_g, tmp) = (self.begin()?, self.open_dir("/tmp")?);
            helper::invoke_op(&tmp, self.user, op, budget_ms(dl))
        };
        self.recheck(linux_stage_evidence_file(
            att,
            path,
            lim.min(helper::FILE_LIMIT),
            run,
        )?)
    }
    fn hash_workspace_file(&self, path: &str, dl: Instant) -> io::Result<Value> {
        let (_g, ws) = (self.begin()?, self.open_workspace()?);
        let op = linux_hash_op(selector(&self.workspace, path)?);
        self.recheck(helper::invoke_op(&ws, self.user, op, budget_ms(dl))?.1)
    }
    fn inspect_workspace_file(
        &self,
        req: &Value,
        dl: Instant,
    ) -> io::Result<(Option<StagedFile>, Value)> {
        let (_g, ws) = (self.begin()?, self.open_workspace()?);
        let res = linux_inspect_workspace_file(
            req,
            |r| selector(&self.workspace, r),
            |op| helper::invoke_op(&ws, self.user, op, budget_ms(dl)),
        )?;
        self.recheck(res)
    }
}
#[cfg(test)]
mod tests;
