use crate::codex_handoff::Source;
use checklist_cli_host::ProvisionedHost;
use checklist_client::commands::BrokerBinding;
use serde::Deserialize;
use std::os::fd::RawFd;

mod broker;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Pair,
    Refresh,
    Serve {
        channel_fd: RawFd,
        peer_uid: u32,
        peer_pid: i32,
        binding: Box<BrokerBinding>,
        handoff: Option<Source>,
    },
    #[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
    Desktop {
        registration: Box<crate::desktop::Registration>,
    },
}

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
        Action::Serve {
            channel_fd,
            peer_uid,
            peer_pid,
            binding,
            handoff,
        } => {
            let channel = broker::Channel {
                fd: channel_fd,
                peer_uid,
                peer_pid,
            };
            broker::serve(
                origin,
                &mut machine,
                &mut control,
                channel,
                *binding,
                handoff,
            )
            .await?;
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
