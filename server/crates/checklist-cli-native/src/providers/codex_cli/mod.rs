//! Provider observations enter through the root supervisor. Model and shim
//! input can only travel on the separate, process-bound conversation channel.

use std::process::ExitCode;

#[cfg(any(target_os = "linux", test))]
#[path = "../claude_cli/mod.rs"]
mod claude_cli;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod installation;
#[cfg(target_os = "linux")]
mod isolation;
#[cfg(target_os = "linux")]
pub(crate) mod linux_broker;
#[cfg(any(target_os = "linux", test))]
mod observation;
#[cfg(target_os = "linux")]
mod peer;
#[cfg(any(target_os = "linux", test))]
use observation::{ObservedRoot, canonical_id, proof_refused};

pub async fn dispatch() -> Option<ExitCode> {
    use std::ffi::OsStr;
    let mut args = std::env::args_os().skip(1);
    let action = args.next()?;
    let result = if action == OsStr::new("provider-host") {
        if args.next().is_some() {
            Err(std::io::Error::other("provider-host takes no arguments"))
        } else {
            #[cfg(target_os = "linux")]
            {
                host::run().await
            }
            #[cfg(not(target_os = "linux"))]
            {
                Err(std::io::Error::other("provider host isolation unavailable"))
            }
        }
    } else if action == OsStr::new("provider-channel") {
        #[cfg(target_os = "linux")]
        if let (Some(socket), Some(origin), None) = (args.next(), args.next(), args.next())
            && let Some(origin) = origin.to_str()
        {
            // A successful exec does not return. The same executable becomes the stdio shim.
            let _ = host::exec_shim(socket.as_ref(), origin).await;
        }
        checklist_cli_host::shim::run(None, checklist_cli_host::shim::DEFAULT_TIMEOUT).await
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
