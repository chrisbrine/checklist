mod pending;

use super::{
    lifecycle,
    provider::{ProviderLaunchProof, VerifiedLaunch},
    provision::Store,
};
use crate::machine_host::mac_channel;
use checklist_cli_capture::BoundWorkspace;
use checklist_cli_host::shim::supervised::{
    ADMITTED, CLI_PATH, PENDING_PROOF, SignedProcess, inherit, isolated_workload_peer,
};
use checklist_client::commands::{BrokerBinding, mcp::channel::write_frame};
use serde_json::json;
use std::time::Duration;
use std::{
    io,
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
    process::{Child, Command, Stdio},
};
use tokio::{
    io::Interest,
    net::UnixStream,
    time::{Instant, timeout, timeout_at},
};

pub(super) trait PeerSource: Send + Sync {
    fn observe_isolated(&self, stream: &UnixStream) -> io::Result<SignedProcess>;
}

pub(super) struct Kernel;

impl PeerSource for Kernel {
    fn observe_isolated(&self, stream: &UnixStream) -> io::Result<SignedProcess> {
        isolated_workload_peer(stream)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct ObservedShim {
    pub(super) process: SignedProcess,
    pub(super) channel_pin: (i32, u64),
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
        let shim = source.observe_isolated(channel)?;
        if shim.uid == 0
            || shim.gid == 0
            || shim.pid <= 1
            || shim.started.0 == 0
            || shim.executable != Path::new(CLI_PATH)
        {
            return Err(io::Error::other("expected a nonroot Mac workload peer"));
        }
        let shim = ObservedShim {
            process: shim,
            channel_pin: mac_channel::socket_pin(channel)?,
        };
        let launch = proof.verify_isolated_launch(&shim)?;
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

pub(super) async fn serve(
    channel: UnixStream,
    store: &Store,
    source: &dyn PeerSource,
    proof: &dyn ProviderLaunchProof,
) -> io::Result<()> {
    let admission = Admission::check(&channel, source, proof)?;
    let _workload = store.claim_peer(admission.shim.process.uid)?;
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
    let credentials = store.credentials().await?;
    check()?;
    let (mut control, child) = spawn(&channel, store.origin())?;
    let pending = pending::Delivery::pin(proof, &admission)?;
    let action = request(&channel, &admission, grant.clone(), pending.as_ref())?;
    let payload = store.provision(credentials, action);
    timeout(Duration::from_secs(5), write_frame(&mut control, &payload)).await??;
    if let Some(pending) = pending {
        let deadline = Instant::now() + pending::BUDGET;
        write_mode(&channel, PENDING_PROOF, &check).await?;
        pending
            .exchange(&mut control, &channel, deadline, &check)
            .await?;
    } else {
        acknowledge_admission(&channel, &check).await?;
    }
    lifecycle::control(control, &grant, || store.credentials(), check).await?;
    drop(child);
    Ok(())
}

async fn acknowledge_admission(
    channel: &UnixStream,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    write_mode(channel, ADMITTED, check).await
}

async fn write_mode(
    channel: &UnixStream,
    mode: u8,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    timeout_at(
        deadline,
        channel.async_io(Interest::WRITABLE, || {
            check()?;
            if Instant::now() >= deadline {
                return Err(io::Error::other("Mac supervisor admission expired"));
            }
            let byte = [mode];
            // SAFETY: the stream owns the descriptor and byte is a live buffer.
            let count = unsafe { libc::send(channel.as_raw_fd(), byte.as_ptr().cast(), 1, 0) };
            if count == 1 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }),
    )
    .await?
}

fn request(
    channel: &UnixStream,
    admission: &Admission,
    binding: BrokerBinding,
    pending: Option<&pending::Delivery>,
) -> io::Result<serde_json::Value> {
    let workspace = admission
        .launch
        .workspace
        .to_str()
        .ok_or_else(|| io::Error::other("Mac workspace path is not valid UTF-8"))?;
    let shim = &admission.shim.process;
    Ok(json!({
        "kind":"serve",
        "channel_fd":channel.as_raw_fd(),
        "peer_uid":shim.uid,
        "peer_pid":shim.pid,
        "mac_peer":{
            "channel_pin":admission.shim.channel_pin,
            "gid":shim.gid,
            "start":shim.started,
            "code_hash":shim.code_hash,
        },
        "binding":binding,
        "workspace_path":workspace,
        "pending_proof":pending.map(|delivery| &delivery.target),
    }))
}

fn host_command(origin: &str, control: OwnedFd) -> Command {
    let mut command = Command::new(CLI_PATH);
    command
        .args(["--server", origin, "host"])
        .env_clear()
        .stdin(Stdio::from(control))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn spawn(channel: &UnixStream, origin: &str) -> io::Result<(UnixStream, Worker)> {
    use std::os::unix::process::CommandExt;

    let (control, child_end) = std::os::unix::net::UnixStream::pair()?;
    control.set_nonblocking(true)?;
    let fd = channel.as_raw_fd();
    let mut command = host_command(origin, child_end.into());
    // SAFETY: the channel stays open until spawn returns. All unrelated
    // supervisor descriptors have CLOEXEC and stdin is the private socket.
    unsafe { command.pre_exec(move || inherit(fd)) };
    let child = Worker(command.spawn()?);
    Ok((UnixStream::from_std(control)?, child))
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests;
