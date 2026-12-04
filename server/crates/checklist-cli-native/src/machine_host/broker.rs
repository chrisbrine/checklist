use crate::codex_handoff::{CAPABILITY, Protected, Source};
#[cfg(target_os = "linux")]
use crate::providers::{
    holder::{ChannelOwner, verify_around_exchange},
    peer::{Peer, PeerInput},
};
use checklist_cli_host::{Control, inherited_stream};
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::channel::{read_value, write_frame},
};
use serde_json::{Value, json};
#[cfg(target_os = "macos")]
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use std::sync::Arc;
use std::{io, os::fd::RawFd, time::Duration};
use tokio::{io::BufReader, net::UnixStream, time::timeout};

#[cfg(target_os = "macos")]
pub(crate) mod mac_channel;
#[cfg(target_os = "macos")]
mod workspace;
#[cfg(target_os = "macos")]
pub(crate) use workspace::stage_workspace;

pub(super) struct Channel {
    pub(super) fd: RawFd,
    pub(super) peer_uid: u32,
    pub(super) peer_pid: i32,
    #[cfg(target_os = "macos")]
    pub(super) mac_peer: mac_channel::Peer,
    #[cfg(target_os = "macos")]
    pub(super) workspace_path: String,
    #[cfg(target_os = "macos")]
    pub(super) pending_proof: Option<checklist_client::commands::ConversationProofTarget>,
}

impl Channel {
    fn connect(&self, owner: u32, fixture: bool) -> io::Result<UnixStream> {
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
        #[cfg(target_os = "macos")]
        self.verify_mac(&socket)?;
        Ok(socket)
    }

    #[cfg(target_os = "macos")]
    fn verify_mac(&self, socket: &UnixStream) -> io::Result<()> {
        self.mac_peer.verify(
            socket,
            self.peer_pid,
            self.peer_uid,
            self.pending_proof.as_ref(),
        )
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
    #[cfg(target_os = "macos")]
    mac_channel::supervisor(control)?;
    let socket = channel.connect(control.owner, fixture)?;
    #[cfg(target_os = "linux")]
    let owner = LinuxOwner::pin(&socket)?;
    #[cfg(target_os = "macos")]
    let peer = socket.peer_cred()?;
    #[cfg(target_os = "macos")]
    let pin = UnixStream::from_std(socket.as_fd().try_clone_to_owned()?.into())?;
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    #[cfg(not(target_os = "macos"))]
    check_origin(&mut reader, origin).await?;
    #[cfg(target_os = "linux")]
    let mut reader = legacy_input(reader, Arc::clone(&owner.1))?;
    binding.capabilities.remove(CAPABILITY);
    let protected = match handoff {
        Some(source) => source.qualify(origin, &binding).await,
        None => None,
    };
    if protected.is_some() {
        binding.capabilities.insert(CAPABILITY.into());
    }
    #[cfg(target_os = "macos")]
    mac_channel::serve(
        machine,
        control,
        (&mut reader, &mut writer),
        (&binding, protected.as_ref()),
        (
            origin,
            &channel.workspace_path,
            peer,
            channel.pending_proof.clone(),
        ),
        || channel.verify_mac(&pin),
    )
    .await?;
    #[cfg(not(target_os = "macos"))]
    serve_legacy(
        machine,
        control,
        (&mut reader, &mut writer),
        &binding,
        protected.as_ref(),
        #[cfg(target_os = "linux")]
        &owner,
    )
    .await?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn serve_legacy(
    machine: &mut Machine,
    control: &mut Control,
    (reader, writer): (
        &mut (impl tokio::io::AsyncBufRead + Unpin),
        &mut tokio::net::unix::OwnedWriteHalf,
    ),
    binding: &BrokerBinding,
    protected: Option<&Protected>,
    #[cfg(target_os = "linux")] owner: &LinuxOwner,
) -> io::Result<()> {
    use checklist_client::commands::mcp::channel::{
        ChannelOptions, serve_with_workspace_and_source,
    };

    let mut control_current = true;
    serve_with_workspace_and_source(
        machine,
        binding,
        reader,
        writer,
        async |reenroll| {
            if !control_current {
                return Err(io::Error::other("supervisor verification did not finish"));
            }
            // A canceled exchange can leave a reply on the control socket.
            control_current = false;
            let exchange = verify(control, reenroll, binding, protected);
            #[cfg(target_os = "linux")]
            let exchange = verify_around_exchange(|| owner.verify(), exchange);
            let result = exchange.await;
            control_current = result.is_ok();
            result
        },
        ChannelOptions {
            verified_workspace: None,
            source: None,
        },
    )
    .await
}

#[cfg(target_os = "linux")]
struct LinuxOwner(ChannelOwner, Arc<Peer>);

#[cfg(target_os = "linux")]
impl LinuxOwner {
    fn pin(socket: &UnixStream) -> io::Result<Self> {
        Peer::arm(socket)?;
        let owner = Self(
            ChannelOwner::pin(socket)?,
            Arc::new(Peer::identify(socket)?),
        );
        owner.verify()?;
        Ok(owner)
    }

    fn verify(&self) -> io::Result<()> {
        self.0.verify(&self.1)
    }
}

#[cfg(target_os = "linux")]
fn legacy_input(
    input: BufReader<tokio::net::unix::OwnedReadHalf>,
    peer: Arc<Peer>,
) -> io::Result<BufReader<PeerInput>> {
    // The fixed origin greeting may precede SO_PASSCRED. No following bytes
    // from the greeting reader may become executable broker input.
    if !input.buffer().is_empty() {
        return Err(io::Error::other(
            "unexpected bytes after broker origin greeting",
        ));
    }
    Ok(BufReader::new(PeerInput::new(input.into_inner(), peer)))
}

async fn check_origin(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    origin: &str,
) -> io::Result<()> {
    let hello = timeout(Duration::from_secs(30), read_value(reader)).await??;
    if hello == json!({"origin":origin}) {
        return Ok(());
    }
    Err(io::Error::other("broker channel origin mismatch"))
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

#[cfg(all(test, target_os = "linux"))]
mod tests;
