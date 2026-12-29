//! Provider observations enter through the root supervisor. Model and shim
//! input can only travel on the separate, process-bound conversation channel.

use std::process::ExitCode;

#[cfg(any(target_os = "linux", all(unix, test)))]
pub(crate) mod holder;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod installation;
#[cfg(target_os = "linux")]
mod isolation;
#[cfg(any(target_os = "linux", all(unix, test)))]
mod launch;
#[cfg(target_os = "linux")]
pub(crate) mod linux_broker;
#[cfg(target_os = "linux")]
pub(crate) mod peer;
#[cfg(target_os = "linux")]
use checklist_cli_native_codex::observation;
#[cfg(any(target_os = "linux", all(unix, test)))]
use checklist_cli_native_proof::cli::proof_refused;

pub async fn dispatch() -> Option<ExitCode> {
    use std::ffi::OsStr;
    let mut args = std::env::args_os().skip(1);
    let action = args.next()?;
    let result = if action == OsStr::new("provider-host") {
        provider_host(args.next().is_some()).await
    } else if action == OsStr::new("provider-channel") {
        #[cfg(target_os = "linux")]
        let channel = shim_channel(args).await;
        #[cfg(not(target_os = "linux"))]
        let channel = None;
        checklist_cli_host::shim::run(channel, checklist_cli_host::shim::DEFAULT_TIMEOUT).await
    } else {
        return None;
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("Checklist provider binding could not be verified.");
            ExitCode::FAILURE
        }
    })
}

async fn provider_host(has_args: bool) -> std::io::Result<()> {
    if has_args {
        return Err(std::io::Error::other("provider-host takes no arguments"));
    }
    #[cfg(target_os = "linux")]
    {
        host::run().await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(std::io::Error::other("provider host isolation unavailable"))
    }
}

#[cfg(target_os = "linux")]
async fn shim_channel(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<checklist_cli_host::shim::Channel> {
    let (Some(socket), Some(origin), None) = (args.next(), args.next(), args.next()) else {
        return None;
    };
    host::open_shim(socket.as_ref(), origin.to_str()?)
        .await
        .ok()
}
