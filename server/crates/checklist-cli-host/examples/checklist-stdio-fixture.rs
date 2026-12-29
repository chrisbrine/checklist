//! Standalone protocol fixture, linked to the production shim library.
//! This executable deliberately injects a synthetic stream; it cannot qualify
//! native discovery, root peer ownership or the signed Mac supervisor.

use checklist_cli_host::shim::{Channel, DEFAULT_TIMEOUT, run};
use std::io;
#[cfg(unix)]
use std::os::fd::FromRawFd;

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let origin = argument(&args, "--server")
        .ok_or_else(|| io::Error::other("synthetic shim requires --server"))?;
    let timeout = argument(&args, "--tool-timeout-secs")
        .map(str::parse)
        .transpose()
        .map_err(io::Error::other)?
        .unwrap_or(DEFAULT_TIMEOUT);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let channel = injected_channel(origin)?;
        run(channel, timeout).await
    })
}

fn argument<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].as_str())
}

fn injected_channel(origin: &str) -> io::Result<Option<Channel>> {
    let Some(value) = std::env::var_os("CHECKLIST_BROKER_FD") else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        let fd = value
            .to_str()
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|fd| *fd >= 3)
            .ok_or_else(|| io::Error::other("invalid synthetic broker descriptor"))?;
        // SAFETY: the fixture parent passes ownership of its dedicated socket FD.
        let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
        socket.set_nonblocking(true)?;
        let socket = tokio::net::UnixStream::from_std(socket)?;
        Ok(Some(Channel::from_verified_stream(socket, origin)))
    }
    #[cfg(not(unix))]
    {
        let _ = (value, origin);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "synthetic broker descriptors require Unix",
        ))
    }
}
