//! `checklist mcp --container`: hand stdin and stdout to the host and wait.
//!
//! The host answers with one JSON line and closes the socket when the channel ends.
//! A socket that closes with no reply means that the host went away: the shim connects
//! again with the same stdin and stdout (see `reconnect`).
//! The shim never serves MCP itself and never holds a credential.

mod reconnect;

use crate::{Refusal, passing::send_stdio_flag};
use checklist_cli_host::shim::container::control;
pub use control::{Reply, wait};
use reconnect::{BACKOFF, Stdio};
use std::{
    io::{self, Read},
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    time::{Duration, Instant},
};

/// The host socket as the containers see it.
pub const SOCKET: &str = "/shared/run/checklist-host.sock";
/// The read-only CLI host socket as the containers see it.
pub const READ_ONLY_SOCKET: &str = "/shared/run/checklist-host-ro.sock";
/// The integration-stdin broker socket as the containers see it.
pub const INTEGRATION_SOCKET: &str = "/shared/run/checklist-host-integration.sock";
/// The most bytes that the host reads from a shim after its reply.
const DRAIN_LIMIT: usize = 64 * 1024;
/// The longest time that the host reads from a shim after its reply, in total.
const DRAIN_TIME: Duration = Duration::from_secs(1);
/// The longest wait for one read of that drain.
const DRAIN_READ: Duration = Duration::from_millis(200);

/// Connect to `socket`, pass this process's stdin and stdout and wait for the host.
/// After a host loss, connect again while the parent process (the provider) is the same.
pub fn run(socket: &Path) -> io::Result<Reply> {
    let parent = std::os::unix::process::parent_id();
    let provider = move || std::os::unix::process::parent_id() == parent;
    let (stdin, stdout) = (io::stdin(), io::stdout());
    let stdio = (stdin.as_fd(), stdout.as_fd());
    reconnect::run(socket, stdio, &BACKOFF, &provider)
}

fn connect(socket: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(socket).map_err(|error| {
        let host = socket.display();
        io::Error::new(
            error.kind(),
            format!("Checklist container host is not available at {host}: {error}"),
        )
    })
}

/// Pass `stdio` on one connection and wait for its reply.
fn exchange(stream: &UnixStream, stdio: Stdio<'_>, reconnected: bool) -> io::Result<Reply> {
    after_send(stream, send_stdio_flag(stream, stdio, reconnected))
}

/// A host that refuses at once (`HOST_BUSY`) can close before the stdio message
/// arrives. Its reply line is then still in the socket: read it. After any failed send
/// the host decides: its reply line, or a close with no reply (a host loss). macOS can
/// fail a send to a closing peer with `EPROTOTYPE`, not only `EPIPE`.
fn after_send(stream: &UnixStream, sent: io::Result<()>) -> io::Result<Reply> {
    match sent {
        Ok(()) => wait(stream),
        Err(error) => wait(stream).map_err(|closed| {
            let message = format!("{closed} (stdio send failed: {error})");
            io::Error::new(closed.kind(), message)
        }),
    }
}

/// Write the host's reply line for one connection.
pub fn answer(stream: &UnixStream, outcome: Result<(), Refusal>) -> io::Result<()> {
    answer_with_pin(stream, outcome, None)
}

pub(crate) fn answer_with_pin(
    stream: &UnixStream,
    outcome: Result<(), Refusal>,
    pin: Option<&str>,
) -> io::Result<()> {
    control::send(stream, outcome.err().map(Refusal::code), pin)?;
    // Read what the shim sent before the host closes: a close with unread data (for
    // example the stdio of a shim refused before `receive_stdio`) resets the connection.
    stream.shutdown(std::net::Shutdown::Write)?;
    drain(stream);
    Ok(())
}

/// Read and drop what the shim sent, for at most `DRAIN_TIME` in total and `DRAIN_LIMIT`
/// bytes. A slow peer cannot hold the connection thread or its descriptor longer.
fn drain(mut stream: &UnixStream) {
    let deadline = Instant::now() + DRAIN_TIME;
    let (mut buffer, mut left) = ([0_u8; 4096], DRAIN_LIMIT);
    while left > 0 {
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(DRAIN_READ);
        if wait.is_zero() || stream.set_read_timeout(Some(wait)).is_err() {
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => left = left.saturating_sub(read),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_shim_reads_an_admission_and_a_refusal_code() {
        let reply = |outcome| {
            let (shim, host) = UnixStream::pair().unwrap();
            let host = std::thread::spawn(move || answer(&host, outcome));
            let reply = wait(&shim).unwrap();
            drop(shim);
            host.join().unwrap().unwrap();
            reply
        };
        assert_eq!(reply(Ok(())), Reply::Admitted);
        let refused = reply(Err(Refusal::WrongContainer));
        assert_eq!(refused, Reply::Refused("WRONG_CONTAINER".into()));
    }

    /// Unread shim data at the host's close would reset the connection before the reply.
    #[test]
    fn an_early_refusal_reaches_a_shim_that_already_sent_data() {
        let (mut shim, host) = UnixStream::pair().unwrap();
        shim.write_all(&[7; 512]).unwrap();
        let host = std::thread::spawn(move || answer(&host, Err(Refusal::UnknownProcess)));
        let refused = wait(&shim).unwrap();
        drop(shim);
        host.join().unwrap().unwrap();
        assert_eq!(refused, Reply::Refused("UNKNOWN_PROCESS".into()));
    }

    /// A peer that sends one byte every 100 ms never meets the per-read timeout; only the
    /// total bound ends the drain.
    #[test]
    fn a_slow_drip_peer_cannot_hold_the_drain() {
        let (mut shim, host) = UnixStream::pair().unwrap();
        let drip = std::thread::spawn(move || drip(&mut shim));
        let start = Instant::now();
        answer(&host, Err(Refusal::UnknownProcess)).unwrap();
        let took = start.elapsed();
        drop(host);
        drip.join().unwrap();
        assert!(took < DRAIN_TIME * 2, "the drain took {took:?}");
    }

    /// Send one byte every 100 ms until the host closes.
    fn drip(shim: &mut UnixStream) {
        while shim.write_all(&[1]).is_ok() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `HOST_BUSY` answers on a non-blocking socket and closes at once. A stdio message
    /// that arrives after that close must not cost the shim the code.
    #[test]
    fn a_late_stdio_message_keeps_the_busy_code() {
        let busy = Reply::Refused("HOST_BUSY".into());
        // The message arrives before the close: the close resets the connection.
        let (mut shim, host) = UnixStream::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        answer(&host, Err(Refusal::Busy)).unwrap();
        shim.write_all(&[7; 64]).unwrap();
        drop(host);
        assert_eq!(wait(&shim).unwrap(), busy);
        // The message is sent after the close: the send fails, the reply is still there.
        let (mut shim, host) = UnixStream::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        answer(&host, Err(Refusal::Busy)).unwrap();
        drop(host);
        let sent = shim.write_all(&[7; 64]);
        assert!(sent.is_err());
        assert_eq!(after_send(&shim, sent).unwrap(), busy);
    }

    #[test]
    fn a_silent_or_malformed_host_is_an_error() {
        let (shim, host) = UnixStream::pair().unwrap();
        drop(host);
        assert!(wait(&shim).is_err());
        let (shim, mut host) = UnixStream::pair().unwrap();
        host.write_all(b"{\"refused\":\"X\",\"path\":\"/etc\"}\n")
            .unwrap();
        drop(host);
        assert!(wait(&shim).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_peer_inside_the_pid_namespace_cannot_authorize_an_upgrade() {
        let (shim, host) = UnixStream::pair().unwrap();
        let pin = "a".repeat(64);
        let host = std::thread::spawn(move || {
            answer_with_pin(&host, Err(Refusal::UnknownShim), Some(&pin)).unwrap();
        });
        assert_eq!(wait(&shim).unwrap(), Reply::Refused("UNKNOWN_SHIM".into()));
        drop(shim);
        host.join().unwrap();
    }
}
