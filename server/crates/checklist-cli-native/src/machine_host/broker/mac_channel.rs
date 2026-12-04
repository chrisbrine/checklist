mod pending;

use super::{Protected, check_origin, verify, workspace};
use checklist_cli_host::{
    Control,
    shim::supervised::{
        CLI_PATH, SOCKET_PATH, SignedProcess, isolated_workload_peer, signed_socket_peer,
    },
};
use checklist_client::commands::{
    BrokerBinding, ConversationProofTarget, Digest, Machine,
    mcp::channel::{ChannelOptions, serve_proven_channel, serve_with_workspace_and_source},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    future::{Future, poll_fn},
    io,
    os::fd::AsRawFd,
    path::Path,
    pin::pin,
    sync::Arc,
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf, UCred},
    },
    sync::{Notify, mpsc, oneshot},
    time::timeout,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    channel_pin: (i32, u64),
    gid: u32,
    start: (u64, u64),
    code_hash: [u8; 20],
}

impl Peer {
    pub(super) fn verify(
        &self,
        socket: &UnixStream,
        pid: i32,
        uid: u32,
        pending: Option<&ConversationProofTarget>,
    ) -> io::Result<()> {
        if self.channel_pin != socket_pin(socket)?
            || socket.local_addr()?.as_pathname() != Some(Path::new(SOCKET_PATH))
            || socket.peer_cred()?.gid() != self.gid
            || self.gid == 0
        {
            return Err(refused());
        }
        let process = isolated_workload_peer(socket)?;
        if (
            process.pid,
            process.uid,
            process.gid,
            process.started,
            process.code_hash,
        ) != (pid, uid, self.gid, self.start, self.code_hash)
        {
            return Err(refused());
        }
        if let Some(pending) = pending
            && pending.channel_pin != pin_digest(self.channel_pin, &process)?
        {
            return Err(refused());
        }
        Ok(())
    }
}

pub(crate) fn pin_digest(pin: (i32, u64), process: &SignedProcess) -> io::Result<Digest> {
    Digest::canonical(&(
        pin,
        process.pid,
        process.uid,
        process.gid,
        process.started,
        process.code_hash,
    ))
    .map_err(io::Error::other)
}

pub(crate) fn socket_pin(socket: &UnixStream) -> io::Result<(i32, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the open socket and the output buffer remain valid.
    if unsafe { libc::fstat(socket.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat returned success.
    let stat = unsafe { stat.assume_init() };
    if stat.st_ino == 0 {
        return Err(refused());
    }
    Ok((stat.st_dev, stat.st_ino))
}

pub(super) fn supervisor(control: &Control) -> io::Result<()> {
    if control.owner != 0 {
        return Err(refused());
    }
    let owner = signed_socket_peer(control.input.get_ref().as_ref(), Path::new(CLI_PATH))?;
    // SAFETY: getppid reads the current process's parent.
    if (owner.uid, owner.gid, owner.pid) != (0, 0, unsafe { libc::getppid() }) {
        return Err(refused());
    }
    Ok(())
}

pub(super) async fn serve(
    machine: &mut Machine,
    control: &mut Control,
    (reader, writer): (&mut BufReader<OwnedReadHalf>, &mut OwnedWriteHalf),
    (binding, protected): (&BrokerBinding, Option<&Protected>),
    (origin, path, peer, proof): (&str, &str, UCred, Option<ConversationProofTarget>),
    recheck: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let revoked = Arc::new(Notify::new());
    let (send, receive) = mpsc::channel(1);
    let options = ChannelOptions {
        verified_workspace: Some(path),
        source: workspace::open(path, binding, peer, revoked.clone())?,
    };
    let enrolled = if let Some(target) = proof {
        pending::greeting(&mut control.input, reader, origin).await?;
        Some(
            pending::admit(
                machine,
                control,
                binding,
                target,
                (reader, writer),
                &recheck,
            )
            .await?,
        )
    } else {
        None
    };
    let verify = async |reenroll| {
        let reply = ask(&send, reenroll).await?;
        recheck()?;
        Ok(reply)
    };
    let conversation = async {
        if let Some(enrolled) = enrolled {
            return serve_proven_channel(machine, enrolled, (reader, writer), verify, options)
                .await;
        }
        check_origin(reader, origin).await?;
        serve_with_workspace_and_source(machine, binding, reader, writer, verify, options).await
    };
    let private_control = verify_control(control, binding, protected, receive);
    first_ready(
        first_ready(
            async {
                revoked.notified().await;
                Ok(())
            },
            private_control,
        ),
        conversation,
    )
    .await
}

pub(crate) async fn first_ready<T>(
    first: impl Future<Output = T>,
    second: impl Future<Output = T>,
) -> T {
    let (mut first, mut second) = (pin!(first), pin!(second));
    poll_fn(|cx| match first.as_mut().poll(cx) {
        Poll::Ready(value) => Poll::Ready(value),
        Poll::Pending => second.as_mut().poll(cx),
    })
    .await
}

fn refused() -> io::Error {
    io::Error::other("unverified Mac broker channel")
}

pub(super) type Verification = (bool, oneshot::Sender<Option<Value>>);

pub(super) async fn ask(
    sender: &mpsc::Sender<Verification>,
    reenroll: bool,
) -> io::Result<Option<Value>> {
    let (reply, answer) = oneshot::channel();
    sender
        .send((reenroll, reply))
        .await
        .map_err(|_| refused())?;
    answer.await.map_err(|_| refused())
}

/// A single owner handles replies and detects control EOF even with an idle shim.
pub(super) async fn verify_control(
    control: &mut Control,
    binding: &BrokerBinding,
    protected: Option<&Protected>,
    mut requests: mpsc::Receiver<Verification>,
) -> io::Result<()> {
    loop {
        let control_event = async {
            if control.input.fill_buf().await?.is_empty() {
                Ok(None)
            } else {
                Err(refused())
            }
        };
        let next = first_ready(control_event, async { Ok(requests.recv().await) }).await?;
        let Some((reenroll, reply)) = next else {
            return Ok(());
        };
        let value = timeout(
            Duration::from_secs(2),
            verify(control, reenroll, binding, protected),
        )
        .await??;
        // A caller whose shim disconnected can drop its request while the
        // supervisor finishes the check. This reply belongs only to that call.
        let _ = reply.send(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mac_supervisor_substituted_descriptor_has_a_different_socket_pin() {
        let (original, _peer) = UnixStream::pair().unwrap();
        let (replacement, _other_peer) = UnixStream::pair().unwrap();
        assert_ne!(
            socket_pin(&original).unwrap(),
            socket_pin(&replacement).unwrap()
        );
    }

    #[tokio::test]
    async fn mac_supervisor_socketpair_is_not_an_accepted_workload_connection() {
        let (original, _peer) = UnixStream::pair().unwrap();
        let peer = Peer {
            channel_pin: socket_pin(&original).unwrap(),
            gid: original.peer_cred().unwrap().gid(),
            start: (1, 2),
            code_hash: [1; 20],
        };
        assert!(peer.verify(&original, 1000, 501, None).is_err());
        assert_eq!(original.local_addr().unwrap().as_pathname(), None);
    }

    #[tokio::test]
    async fn mac_supervisor_private_control_rejects_nonroot_before_signature() {
        use tokio::io::BufReader;

        let (control, _peer) = UnixStream::pair().unwrap();
        let (input, output) = control.into_split();
        let control = Control {
            input: BufReader::new(input),
            output,
            owner: 501,
        };
        assert!(supervisor(&control).is_err());
    }
    #[tokio::test]
    async fn mac_supervisor_worker_observes_control_eof_while_shim_is_idle() {
        use checklist_client::commands::Digest;
        use tokio::{io::BufReader, time::timeout};

        let (control, remote) = UnixStream::pair().unwrap();
        let (input, output) = control.into_split();
        let mut control = Control {
            input: BufReader::new(input),
            output,
            owner: 501,
        };
        let binding = BrokerBinding {
            provider: "codex".into(),
            native_installation: "fixture-installation".into(),
            conversation: "fixture-conversation".into(),
            subagent: None,
            parent_session: None,
            workspace_id: "fixture-workspace".into(),
            root_ref: "fixture-root".into(),
            root_fingerprint: Digest::hash(b"fixture"),
            binding_scope: "codex_desktop".into(),
            roles: ["worker".into()].into(),
            capabilities: Default::default(),
        };
        let (_still_idle, requests) = mpsc::channel(1);
        drop(remote);
        timeout(
            std::time::Duration::from_secs(1),
            verify_control(&mut control, &binding, None, requests),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
