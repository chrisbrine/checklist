use super::{ObservedShim, Store, super::Kernel};
use crate::desktop_providers::claude::macos::{
    MacProcess, MacWorkspace, account_home, hardened_shim, live_cdhash, matches_peer, workspace,
};
use checklist_cli_capture::BoundWorkspace;
use checklist_cli_host::mac_machine::Provider;
use checklist_cli_native_proof::macos::stdio::{Stdio, Transport};
use checklist_client::commands::BrokerBinding;
use std::{io, path::PathBuf};
use tokio::net::UnixStream;
use uuid::Uuid;

#[derive(PartialEq, Eq)]
pub(in super::super) struct Worker {
    child: MacProcess,
    pub(super) process: MacProcess,
    pub(super) home: PathBuf,
    pub(super) provider: Provider,
    code: [u8; 20],
    pub(super) cwd: MacWorkspace,
    parent_cwd: MacWorkspace,
    stdio: Stdio,
}

impl Worker {
    pub(in super::super) fn identify(shim: &ObservedShim) -> Option<Self> {
        let (child, process) = parent(shim)?;
        let home = account_home(process.uid)?;
        let provider = Provider::identify_local(process.pid, &home)?;
        let code = live_cdhash(process.pid as i32)?;
        let cwd = workspace(child.pid)?;
        let parent_cwd = workspace(process.pid)?;
        if !provider.admits_parent(cwd == parent_cwd, &parent_cwd.path, &home, || {
            crate::desktop_providers::codex::macos::local_app_server(process.pid)
        }) {
            return None;
        }
        let stdio = Stdio::observe(child.pid, process.pid, Transport::Pipe)
            .or_else(|_| Stdio::observe(child.pid, process.pid, Transport::Socket))
            .ok()?;
        let worker = Self {
            child,
            process,
            home,
            provider,
            code,
            cwd,
            parent_cwd,
            stdio,
        };
        worker.current().then_some(worker)
    }

    fn current(&self) -> bool {
        Provider::protected_root(
            &self.cwd.path,
            (self.process.uid, self.process.gid),
            (self.cwd.device, self.cwd.inode),
        )
        .is_ok()
            && workspace(self.child.pid).as_ref() == Some(&self.cwd)
            && workspace(self.process.pid).as_ref() == Some(&self.parent_cwd)
            && MacProcess::read(self.process.pid) == Some(self.process)
            && MacProcess::read(self.child.pid) == Some(self.child)
    }

    pub(super) fn binding(&self, store: &Store, conversation: Uuid) -> io::Result<BrokerBinding> {
        let owner = (self.process.uid, self.process.gid);
        let path = &self.cwd.path;
        let grant = store.local_grant(self.provider, owner, path, conversation, self.code)?;
        let root = BoundWorkspace::from_observed_root(path, &grant)?;
        if !root.matches_identity(self.cwd.device, self.cwd.inode) {
            return Err(io::Error::other(
                "Mac provider workspace fingerprint changed",
            ));
        }
        Ok(grant)
    }

    pub(super) fn check(&self, stream: &UnixStream, shim: &ObservedShim) -> io::Result<()> {
        if ObservedShim::observe(stream, &Kernel)? != *shim
            || Worker::identify(shim).as_ref() != Some(self)
        {
            return Err(io::Error::other(
                "Mac provider process or workspace changed",
            ));
        }
        Ok(())
    }

    pub(super) fn generation(&self, store: &Store) -> io::Result<Uuid> {
        let p = self.process;
        let installation =
            store.desktop_installation(self.provider, (p.uid, p.gid), &self.cwd.path)?;
        BrokerBinding::claude_desktop_worker_generation(
            &installation.to_string(),
            p.pid,
            (p.uid, p.gid),
            p.started,
            Some(p.version),
        )
        .map_err(io::Error::other)
    }
}

fn parent(shim: &ObservedShim) -> Option<(MacProcess, MacProcess)> {
    let peer = &shim.process;
    let child = MacProcess::read(peer.pid.try_into().ok()?)?;
    let process = MacProcess::read(child.parent)?;
    let expected = (peer.pid, (peer.uid, peer.gid), peer.started);
    if !child.is_child_of(process)
        || !matches_peer(&shim.audit_token, expected, child)
        || !hardened_shim(peer.pid)
        || !hardened_shim(process.pid as i32)
    {
        return None;
    }
    Some((child, process))
}
