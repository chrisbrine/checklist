use crate::codex_handoff::{CAPABILITY, Protected, Source};
use checklist_cli_host::{Control, inherited_stream};
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::channel::{read_value, serve as serve_channel, write_frame},
};
use serde_json::{Value, json};
use std::{io, os::fd::RawFd, time::Duration};
use tokio::{io::BufReader, net::UnixStream, time::timeout};

pub(super) struct Channel {
    pub(super) fd: RawFd,
    pub(super) peer_uid: u32,
    pub(super) peer_pid: i32,
}

impl Channel {
    fn connect(self, owner: u32, fixture: bool) -> io::Result<UnixStream> {
        let socket = inherited_stream(self.fd)?;
        let peer = socket.peer_cred()?;
        // The provider supervisor verifies start time, executable, lineage
        // and isolation before passing this exact connection to us.
        if (!fixture && (self.peer_uid == 0 || self.peer_uid == owner))
            || peer.uid() != self.peer_uid
            || self.peer_pid <= 0
            || peer.pid() != Some(self.peer_pid)
        {
            return Err(io::Error::other("unverified broker channel peer"));
        }
        Ok(socket)
    }
}

pub(super) async fn serve(
    origin: &str,
    machine: &mut Machine,
    control: &mut Control,
    channel: Channel,
    mut binding: BrokerBinding,
    handoff: Option<Source>,
) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = handoff
        .as_ref()
        .is_some_and(|source| source.fixture(origin, &binding));
    let socket = channel.connect(control.owner, fixture)?;
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    let hello = timeout(Duration::from_secs(30), read_value(&mut reader)).await??;
    if hello != json!({"origin":origin}) {
        return Err(io::Error::other("broker channel origin mismatch").into());
    }
    binding.capabilities.remove(CAPABILITY);
    let protected = match handoff {
        Some(source) => source.qualify(origin, &binding).await,
        None => None,
    };
    if protected.is_some() {
        binding.capabilities.insert(CAPABILITY.into());
    }
    serve_channel(
        machine,
        &binding,
        &mut reader,
        &mut writer,
        async |reenroll| verify(control, reenroll, &binding, protected.as_ref()).await,
    )
    .await?;
    Ok(())
}

async fn verify(
    control: &mut Control,
    reenroll: bool,
    binding: &BrokerBinding,
    protected: Option<&Protected>,
) -> io::Result<Option<Value>> {
    let request = json!({"verify_binding":true,"reenroll":reenroll});
    write_frame(&mut control.output, &request).await?;
    let mut verified = read_value(&mut control.input).await?;
    let mut current: BrokerBinding =
        serde_json::from_value(verified["verified_binding"].take()).map_err(io::Error::other)?;
    current.capabilities.remove(CAPABILITY);
    if let Some(protected) = protected {
        if !protected.is_current() {
            return Err(io::Error::other("Codex handoff source changed"));
        }
        current.capabilities.insert(CAPABILITY.into());
    }
    if current != *binding {
        return Err(io::Error::other(
            "supervisor could not confirm the conversation binding",
        ));
    }
    Ok(verified.get_mut("machine_credentials").map(Value::take))
}
