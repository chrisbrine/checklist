#[cfg(unix)]
use crate::codex_handoff::Source;
#[cfg(unix)]
use checklist_cli_host::ProvisionedHost;
#[cfg(unix)]
use checklist_client::commands::BrokerBinding;
#[cfg(unix)]
use serde::Deserialize;
#[cfg(unix)]
use std::os::fd::RawFd;

#[cfg(unix)]
mod broker;
#[cfg(target_os = "macos")]
pub(crate) use broker::{mac_channel, stage_workspace};

#[cfg(unix)]
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Pair,
    Refresh,
    Serve(Box<ServeRequest>),
    #[cfg(target_os = "macos")]
    ServeShared(Box<mac_channel::SharedPeer>),
    #[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
    Desktop {
        registration: Box<crate::desktop::Registration>,
    },
}

#[cfg(unix)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServeRequest {
    channel_fd: RawFd,
    peer_uid: u32,
    peer_pid: i32,
    binding: BrokerBinding,
    handoff: Option<Source>,
    #[cfg(target_os = "macos")]
    mac_peer: mac_channel::Peer,
    #[cfg(target_os = "macos")]
    workspace_path: String,
    #[cfg(target_os = "macos")]
    pending_proof: Option<checklist_client::commands::ConversationProofTarget>,
}

#[cfg(unix)]
impl ServeRequest {
    async fn serve(
        self,
        origin: &str,
        machine: &mut checklist_client::commands::Machine,
        control: &mut checklist_cli_host::Control,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let channel = broker::Channel {
            fd: self.channel_fd,
            peer_uid: self.peer_uid,
            peer_pid: self.peer_pid,
            #[cfg(target_os = "macos")]
            mac_peer: self.mac_peer,
            #[cfg(target_os = "macos")]
            workspace_path: self.workspace_path,
            #[cfg(target_os = "macos")]
            pending_proof: self.pending_proof,
        };
        broker::serve(
            origin,
            machine,
            control,
            channel,
            self.binding,
            self.handoff,
        )
        .await
    }
}

#[cfg(unix)]
pub async fn run(origin: &str) -> Result<(), Box<dyn std::error::Error>> {
    let ProvisionedHost {
        mut control,
        mut machine,
        action,
    } = ProvisionedHost::connect(origin, |action| matches!(action, Action::Pair)).await?;
    let result = match action {
        Action::Pair => machine.machine_enrollment()?,
        Action::Refresh => {
            machine.refresh().await?;
            machine.machine_enrollment()?
        }
        Action::Serve(request) => return request.serve(origin, &mut machine, &mut control).await,
        #[cfg(target_os = "macos")]
        Action::ServeShared(request) => {
            request.serve(origin, &mut machine, &mut control).await?;
            return Ok(());
        }

        #[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
        Action::Desktop { registration } => {
            crate::desktop::run(
                &mut machine,
                *registration,
                &mut control.input,
                &mut control.output,
            )
            .await?;
            return Ok(());
        }
    };
    control.reply(&result).await?;
    Ok(())
}

#[cfg(not(unix))]
pub async fn run(_origin: &str) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        let dir = checklist_cli_host::windows_credentials::WindowsCredentialStore::default_dir()?;
        if dir.exists() {
            let store = checklist_cli_host::windows_credentials::WindowsCredentialStore::open(dir)?;
            let _ = store.dir();
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Checklist machine host supervisor is not yet available on this platform; use `checklist mcp` or `checklist integration` instead",
    )
    .into())
}
