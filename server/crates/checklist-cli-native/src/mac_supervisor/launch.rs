mod local;
mod pending;
mod shared;

use super::{
    provider::{Desktop, ProviderLaunchProof, VerifiedLaunch},
    provision::Store,
};
use crate::{desktop_providers::claude::macos::audited_peer, machine_host::mac_channel};
use checklist_cli_capture::BoundWorkspace;
use checklist_cli_host::shim::supervised::{
    ADMITTED, CLI_ADMITTED, CLI_PATH, PENDING_PROOF, SignedProcess, at_step,
    isolated_workload_peer, provisioning_request, spawn, supervise_control, write_mode,
};
use checklist_cli_native_codex::mac_exec::Launch;
use checklist_client::commands::mcp::channel::write_frame;
use serde_json::json;
use std::{io, path::Path};
use std::{sync::Arc, time::Duration};
use tokio::{
    net::UnixStream,
    time::{Instant, timeout},
};

pub(super) trait PeerSource: Send + Sync {
    fn observe(&self, stream: &UnixStream) -> io::Result<(SignedProcess, [u32; 8])>;
}

pub(super) struct Kernel;

impl PeerSource for Kernel {
    fn observe(&self, stream: &UnixStream) -> io::Result<(SignedProcess, [u32; 8])> {
        let process = isolated_workload_peer(stream)?;
        let audit = audited_peer(
            stream,
            process.pid,
            (process.uid, process.gid),
            process.started,
        )?;
        Ok((process, audit))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ObservedShim {
    pub(super) process: SignedProcess,
    pub(super) channel_pin: (i32, u64),
    pub(super) audit_token: [u32; 8],
}

struct Admission {
    shim: ObservedShim,
    launch: VerifiedLaunch,
}

impl Admission {
    fn check(
        channel: &UnixStream,
        source: &dyn PeerSource,
        proof: &dyn ProviderLaunchProof,
    ) -> io::Result<Self> {
        let shim = ObservedShim::observe(channel, source)?;
        Self::from_shim(shim, proof)
    }

    fn from_shim(shim: ObservedShim, proof: &dyn ProviderLaunchProof) -> io::Result<Self> {
        let launch = proof.verify_launch(&shim)?;
        let process = &launch.process;
        if (process.uid, process.gid) != (shim.process.uid, shim.process.gid)
            || process.pid <= 1
            || process.pid == shim.process.pid
            || process.started.0 == 0
            || !process.executable.is_absolute()
            || !launch.workspace.is_absolute()
            || launch.conversation.is_nil()
            || launch.installation.is_nil()
        {
            return Err(io::Error::other(
                "Mac provider launch does not match this workload",
            ));
        }
        Ok(Self { shim, launch })
    }

    fn verify(
        &self,
        channel: &UnixStream,
        source: &dyn PeerSource,
        proof: &dyn ProviderLaunchProof,
    ) -> io::Result<()> {
        let current = Self::check(channel, source, proof)?;
        if current.shim != self.shim || current.launch != self.launch {
            return Err(io::Error::other("Mac conversation launch changed"));
        }
        Ok(())
    }
}

impl ObservedShim {
    fn observe(channel: &UnixStream, source: &dyn PeerSource) -> io::Result<Self> {
        let (shim, audit_token) = source.observe(channel)?;
        if shim.uid == 0
            || shim.gid == 0
            || shim.pid <= 1
            || shim.started.0 == 0
            || shim.executable != Path::new(CLI_PATH)
        {
            return Err(io::Error::other("expected a nonroot Mac workload peer"));
        }
        Ok(Self {
            process: shim,
            channel_pin: mac_channel::socket_pin(channel)?,
            audit_token,
        })
    }

    fn wire(&self) -> serde_json::Value {
        json!({
            "channel_pin": self.channel_pin,
            "gid": self.process.gid,
            "start": self.process.started,
            "code_hash": self.process.code_hash,
        })
    }
}

pub(super) async fn serve(channel: UnixStream, store: Arc<Store>) -> io::Result<()> {
    let source = Kernel;
    let shim = ObservedShim::observe(&channel, &source).map_err(at_step("workload peer check"))?;
    if let Some(app) = shared::identify(&shim) {
        return shared::serve(channel, &store, &source, shim, app).await;
    }
    if let Some(worker) = local::Worker::identify(&shim) {
        // Keep the shared MCP exchange on one thread. The supervisor's
        // existing worker limit and join set still bound its lifetime.
        let runtime = tokio::runtime::Handle::current();
        return tokio::task::spawn_blocking(move || {
            runtime.block_on(local::serve(channel, &store, shim, worker))
        })
        .await
        .map_err(io::Error::other)?;
    }
    let proof = Desktop(&store);
    let admission = Admission::from_shim(shim, &proof).map_err(at_step("provider launch proof"))?;
    serve_exclusive(channel, &store, &source, &proof, admission)
        .await
        .map_err(at_step("workload session"))
}

async fn serve_exclusive(
    channel: UnixStream,
    store: &Arc<Store>,
    source: &Kernel,
    proof: &Desktop<'_>,
    admission: Admission,
) -> io::Result<()> {
    let _workload = store.claim_peer(admission.launch.canonical_conversation()?)?;
    let grant = store.grant(&admission.launch)?;
    let root = BoundWorkspace::from_observed_root(&admission.launch.workspace, &grant)?;
    let check = || {
        admission.verify(&channel, source, proof)?;
        root.verify()?;
        if store.grant(&admission.launch)? != grant {
            return Err(io::Error::other("Mac workspace grant changed"));
        }
        Ok(())
    };
    let callback = pending::Callback::bind()?;
    let pending = pending::Delivery::pin(&admission, &grant, &callback)?;
    let credentials = store.credentials().await?;
    let action = provisioning_request(
        &channel,
        (&admission.shim.process, admission.shim.wire()),
        &admission.launch.workspace,
        &grant,
        Some(&pending.target),
    )?;
    let payload = store.provision(credentials, action).await;
    check()?;
    let (mut control, child) = spawn(&channel, store.origin())?;
    timeout(Duration::from_secs(5), write_frame(&mut control, &payload)).await??;
    let deadline = Instant::now() + pending::BUDGET;
    write_mode(&channel, PENDING_PROOF, &check).await?;
    let recipient = pending
        .exchange(&mut control, &channel, deadline, &check)
        .await?;
    let _wake = recipient.map(|recipient| {
        super::wake::claude(
            store.clone(),
            grant.clone(),
            recipient,
            admission.launch.clone(),
            admission.shim.clone(),
            callback.listener(),
        )
    });
    supervise_control(control, &grant, || store.credentials(), check).await?;
    drop(child);
    Ok(())
}

pub(super) async fn serve_codex_exec(
    channel: UnixStream,
    store: &Store,
    source: &dyn PeerSource,
    launch: &Launch,
    config: &super::provision::CodexExec,
) -> io::Result<()> {
    let shim = ObservedShim::observe(&channel, source)?;
    let stdio = || {
        let process = &shim.process;
        launch.stdio(
            process.pid,
            (process.uid, process.gid),
            process.started,
            &shim.audit_token,
        )
    };
    let pinned = stdio()?;
    let _workload = store.claim_peer(launch.thread)?;
    let grant = store.codex_exec_binding(config, launch.thread)?;
    let workspace = launch.workspace();
    let root = BoundWorkspace::from_observed_root(&workspace.path, &grant)?;
    if !root.matches_identity(workspace.device, workspace.inode) {
        return Err(io::Error::other(
            "Mac Codex exec workspace identity changed",
        ));
    }
    let check = || {
        if ObservedShim::observe(&channel, source)? != shim
            || stdio()? != pinned
            || store.codex_exec_binding(config, launch.thread)? != grant
        {
            return Err(io::Error::other("Mac Codex exec launch changed"));
        }
        root.verify()
    };
    let credentials = store.credentials().await?;
    let action = provisioning_request(
        &channel,
        (&shim.process, shim.wire()),
        &workspace.path,
        &grant,
        None,
    )?;
    let payload = store.provision(credentials, action).await;
    check()?;
    let (mut control, child) = spawn(&channel, store.origin())?;
    timeout(Duration::from_secs(5), write_frame(&mut control, &payload)).await??;
    write_mode(&channel, CLI_ADMITTED, &check).await?;
    supervise_control(control, &grant, || store.credentials(), check).await?;
    drop(child);
    Ok(())
}

async fn acknowledge_admission(
    channel: &UnixStream,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    write_mode(channel, ADMITTED, check).await
}

#[cfg(test)]
mod tests;
