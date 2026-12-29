//! Admitted container channel state and live holder/workspace recheck.
use super::{Host, peer, read_only, workspace};
use crate::Refusal;
use crate::admission::{Admission, Policy, ProviderKind, admit, admit_read_only};
use crate::config::Issuer;
use crate::container::{LiveContainer, members};
use crate::passing::receive_stdio;
use crate::procfs::{Process, Stat};
use crate::stdio::Stdio;
use checklist_cli_container_relay::retry_transient_holder;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const CGROUPS: &str = "/sys/fs/cgroup";

pub struct Channel {
    pub container: LiveContainer,
    pub provider: ProviderKind,
    pub issuer: String,
    pub read_only: bool,
    pub(crate) t3_container: bool,
    pub(super) workspace: Option<workspace::Workspace>,
    pub(super) configured: Vec<(String, String)>,
    pub requests: Stdio,
    pub replies: Stdio,
    pub(super) shim: (i32, Stat),
    pub(super) parent: (i32, Stat),
    pub(super) user: (u32, u32),
    pub(super) ends: [peer::End; 2],
    pub(super) net: OwnedFd,
    pub(super) proc: PathBuf,
    pub(super) entry: Issuer,
    pub(super) dynamic: AtomicBool,
    pub(super) conflict: Option<workspace::RouteConflict>,
    pub(crate) reconnected: bool,
}
impl Channel {
    pub(crate) fn channel_key(&self) -> Option<String> {
        let (shim, parent) = (
            (self.shim.0, self.shim.1.start),
            (self.parent.0, self.parent.1.start),
        );
        (!self.read_only)
            .then(|| checklist_cli_container_relay::channel_key(&self.container.id, shim, parent))
    }
    pub(crate) fn is_dynamic(&self) -> bool {
        self.dynamic.load(Ordering::Relaxed)
    }
    pub(crate) fn mark_dynamic(&self, on: bool) {
        self.dynamic.fetch_or(on, Ordering::Relaxed);
    }
    pub fn recheck(&self) -> Result<(), Refusal> {
        let adm = Admission {
            container: &self.container,
            provider: self.provider,
            shim: self.shim,
            parent: self.parent,
        };
        let (host, net) = (std::process::id().cast_signed(), self.net.as_fd());
        retry_transient_holder(|| {
            let mut scope = members(&self.proc, Path::new(CGROUPS), &self.container)?;
            scope.push(host);
            peer::verify_ends(&self.ends, &adm, (&self.proc, &scope), host, net)
        })?;
        let Some(ws) = self.workspace.as_ref().filter(|_| !self.read_only) else {
            return Ok(());
        };
        let proc = self.cwd_process(ws);
        let folder = |cwd| ws.folder(cwd, &self.container.id, &self.configured);
        if self.is_dynamic() && workspace::Cwd::read(&proc).and_then(folder).is_err() {
            return Err(Refusal::FolderRouteChanged);
        }
        let same = |f: workspace::Workspace| {
            f.path == ws.path
                && f.identity == ws.identity
                && f.observed_path == ws.observed_path
                && f.observed_identity == ws.observed_identity
                && f.repo_bound == ws.repo_bound
        };
        workspace::matching(&proc, &self.entry)
            .ok()
            .flatten()
            .is_some_and(same)
            .then_some(())
            .ok_or(Refusal::FolderRouteChanged)
    }
    pub(super) fn cwd_process(&self, ws: &workspace::Workspace) -> Process {
        Process::new(
            &self.proc,
            if ws.shared.is_some() {
                self.shim.0
            } else {
                self.parent.0
            },
        )
    }
}
pub(super) fn log_refusal(refusal: Refusal) {
    crate::journal::log(format_args!("refused {}", refusal.code()));
}
pub fn diagnostics(channel: &Channel) -> Result<(), Refusal> {
    channel.recheck()?;
    Err(Refusal::DiagnosticsOnly)
}
impl Host {
    pub(super) fn admit(
        &self,
        stream: &StdUnixStream,
        read_only: bool,
    ) -> Result<Channel, Refusal> {
        let cred = peer::credentials(stream)?;
        if (cred.uid, cred.gid) != (self.config.uid, self.config.gid) {
            return Err(Refusal::WrongUser);
        }
        let pidfd = peer::pidfd(stream)?;
        let live = self.live_containers_for(Some(cred.pid))?;
        let providers = self.config.provider_paths();
        let policy = Policy {
            uid: self.config.uid,
            gid: self.config.gid,
            shims: &self.shims,
            providers: &providers,
        };
        let mut adm = if read_only {
            admit_read_only(&self.proc, &policy, &live, cred.pid)?
        } else {
            admit(&self.proc, &policy, &live, cred.pid)?
        };
        if peer::pidfd_pid(&pidfd)? != cred.pid {
            return Err(Refusal::UnknownProcess);
        }
        let (issuer, preset) = self.resolve_issuer(&mut adm, cred.pid, read_only)?;
        self.channel(stream, &adm, issuer, preset, read_only)
    }
    fn resolve_issuer<'a>(
        &'a self,
        adm: &mut Admission<'_>,
        pid: i32,
        read_only: bool,
    ) -> Result<(&'a Issuer, Option<workspace::Workspace>), Refusal> {
        if read_only {
            let name = &adm.container.name;
            let (iss, ws) =
                read_only::select_issuer_workspace(&self.proc, &self.config, pid, name)?;
            adm.provider = iss.provider;
            return Ok((iss, Some(ws)));
        }
        let iss = self.config.issuer(&adm.container.name, adm.provider);
        Ok((iss.ok_or(Refusal::UnknownProcess)?, None))
    }
    fn channel(
        &self,
        stream: &StdUnixStream,
        adm: &Admission<'_>,
        issuer: &Issuer,
        preset: Option<workspace::Workspace>,
        read_only: bool,
    ) -> Result<Channel, Refusal> {
        let (requests, replies, reconnected) = receive_stdio(stream)?;
        let net = peer::network(&self.proc, (adm.shim.0, adm.parent.0), adm.container)?;
        let ends = [
            peer::End::of(&requests, net.as_fd())?,
            peer::End::of(&replies, net.as_fd())?,
        ];
        let mut ch = Channel {
            container: adm.container.clone(),
            provider: adm.provider,
            issuer: issuer.name.clone(),
            read_only,
            t3_container: adm.container.name == self.config.t3_container,
            workspace: preset,
            configured: self.configured_workspaces(&adm.container.name),
            requests,
            replies,
            shim: adm.shim,
            parent: adm.parent,
            user: (self.config.uid, self.config.gid),
            ends,
            net,
            proc: self.proc.clone(),
            entry: issuer.clone(),
            dynamic: Default::default(),
            conflict: None,
            reconnected: reconnected && !read_only,
        };
        ch.recheck()?;
        if !read_only {
            ch.workspace = workspace::select(&self.proc, adm, issuer)?;
            ch.conflict = self.route_conflict(&ch);
        }
        adm.recheck(&self.proc)?;
        Ok(ch)
    }
    fn route_conflict(&self, ch: &Channel) -> Option<workspace::RouteConflict> {
        let ws = ch.workspace.as_ref()?;
        let issuers: Vec<_> = self.config.container_issuers(&ch.container.name).collect();
        let (dir, routes) = workspace::route_conflict(&ch.cwd_process(ws), &issuers)?;
        let ctx = (
            ch.container.name.as_str(),
            ws.repo_bound,
            ch.issuer.as_str(),
            ws.path.as_str(),
        );
        checklist_cli_container_relay::route_conflict::log_and_filter(ctx, dir, routes)
    }
    fn configured_workspaces(&self, container: &str) -> Vec<(String, String)> {
        self.config
            .container_issuers(container)
            .flat_map(|iss| iss.workspaces.iter().map(|p| (iss.name.clone(), p.clone())))
            .collect()
    }
}
