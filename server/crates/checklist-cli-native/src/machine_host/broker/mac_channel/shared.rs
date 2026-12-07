use super::{Peer, check_origin, first_ready, supervisor, workspace};
use crate::desktop_providers::codex::{
    SharedCandidate, SharedController, SharedRequest, serve_shared_channel, shared_control_loop,
    shared_controller,
};
use checklist_cli_host::{Control, inherited_stream};
use checklist_client::commands::Machine;
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    os::fd::{AsFd, RawFd},
    sync::Arc,
};
use tokio::{io::BufReader, net::UnixStream, sync::Notify};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedPeer {
    channel_fd: RawFd,
    peer_uid: u32,
    peer_pid: i32,
    mac_peer: Peer,
}

impl SharedPeer {
    pub(crate) async fn serve(
        &self,
        origin: &str,
        machine: &mut Machine,
        control: &mut Control,
    ) -> io::Result<()> {
        supervisor(control)?;
        let socket = inherited_stream(self.channel_fd)?;
        let peer = socket.peer_cred()?;
        let pin = UnixStream::from_std(socket.as_fd().try_clone_to_owned()?.into())?;
        let check = || {
            self.mac_peer
                .verify(&pin, self.peer_pid, self.peer_uid, None)
        };
        check()?;
        let (input, mut output) = socket.into_split();
        let mut input = BufReader::new(input);
        let (controller, inbox) = shared_controller();
        let host = async |request| checked_request(&controller, &check, request).await;
        let source = |candidate: &SharedCandidate| {
            workspace::open(
                &candidate.workspace,
                &candidate.binding,
                peer,
                Arc::new(Notify::new()),
            )
        };
        let conversation = async {
            check_origin(&mut input, origin).await?;
            serve_shared_channel(machine, (&mut input, &mut output), host, source).await
        };
        first_ready(
            shared_control_loop(&mut control.input, &mut control.output, inbox),
            conversation,
        )
        .await
    }
}

async fn checked_request(
    controller: &SharedController,
    check: impl Fn() -> io::Result<()>,
    request: SharedRequest,
) -> io::Result<Value> {
    if matches!(
        request,
        SharedRequest::Release { .. } | SharedRequest::AwaitControl
    ) {
        return controller.request(request).await;
    }
    check()?;
    let response = controller.request(request).await?;
    check()?;
    Ok(response)
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
