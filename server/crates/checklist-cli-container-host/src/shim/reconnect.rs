//! Keep the provider's stdio when the host goes away.
//!
//! The host writes its reply line only when a channel ends. A socket that closes with
//! no byte means that the host stopped, crashed or restarted. The provider still holds
//! its end of the stdio, and Claude Code and Codex do not start a stdio MCP server
//! again. The shim therefore connects again and passes the same stdin and stdout. The
//! new host runs the full admission. A reply ends the shim as before; only `HOST_BUSY`
//! during a reconnect is a reason to try again, because many shims reconnect at once.

use super::{Reply, connect, exchange};
use std::{
    io,
    os::{fd::BorrowedFd, unix::net::UnixStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// The shim's stdin and stdout, which it passes on each connection.
pub(super) type Stdio<'a> = (BorrowedFd<'a>, BorrowedFd<'a>);

/// The waits between connection attempts after the shim lost the host.
#[derive(Clone, Copy, Debug)]
pub(super) struct Backoff {
    /// The first wait.
    first: Duration,
    /// The longest wait. Each wait doubles until it is this long.
    most: Duration,
    /// The longest time from a loss to the last attempt.
    total: Duration,
    /// A connection that stayed this long starts a new `total` at its loss.
    stable: Duration,
    /// The first wait adds the process ID modulo this, so the shims of one restart
    /// do not all connect in the same instant.
    spread: Duration,
}

/// 0.5 s, doubled to 5 s, for at most 5 minutes after a loss.
pub(super) const BACKOFF: Backoff = Backoff {
    first: Duration::from_millis(500),
    most: Duration::from_secs(5),
    total: Duration::from_secs(300),
    stable: Duration::from_secs(30),
    spread: Duration::from_millis(500),
};

const BUSY: &str = "HOST_BUSY";

/// Pass `stdio` until the host replies. A failed first connection ends the shim as
/// before. After a loss the shim connects again until `backoff.total` ends or
/// `provider` reports that the provider ended.
pub(super) fn run(
    socket: &Path,
    stdio: Stdio<'_>,
    backoff: &Backoff,
    provider: &dyn Fn() -> bool,
) -> io::Result<Reply> {
    let mut stream = connect(socket)?;
    let mut window: Option<Window> = None;
    let mut reconnected = false;
    loop {
        let start = Instant::now();
        let reply = exchange(&stream, stdio, reconnected);
        if !again(&reply, reconnected) {
            return reply;
        }
        if start.elapsed() >= backoff.stable {
            window = None;
        }
        let current = window.get_or_insert_with(|| Window::new(backoff));
        stream = reconnect(socket, current, provider)?;
        reconnected = true;
    }
}

/// The host went away without a reply, or it was busy during a reconnect.
fn again(reply: &io::Result<Reply>, reconnecting: bool) -> bool {
    match reply {
        Ok(Reply::Refused(code)) => reconnecting && code == BUSY,
        Ok(Reply::Admitted | Reply::Upgrade(_)) => false,
        Err(error) => is_lost(error),
    }
}

fn is_lost(error: &io::Error) -> bool {
    let lost = matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    );
    if lost {
        eprintln!("Checklist container host went away ({error}); connecting again");
    }
    lost
}

fn reconnect(
    socket: &Path,
    window: &mut Window,
    provider: &dyn Fn() -> bool,
) -> io::Result<UnixStream> {
    let mut last = None;
    while let Some(wait) = window.next_wait() {
        thread::sleep(wait);
        if !provider() {
            let message = "the provider ended while the Checklist container host was away";
            return Err(io::Error::other(message));
        }
        match connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    let cause = last.map_or_else(|| "no attempt".to_owned(), |error| error.to_string());
    let message = format!(
        "Checklist container host did not come back (last attempt: {cause}). Recovery: verify checklist-container-host.service is running, reload MCP or start a new conversation, and call command_status before retrying any in-flight write."
    );
    Err(io::Error::new(io::ErrorKind::TimedOut, message))
}

/// The attempts after one loss.
struct Window {
    deadline: Instant,
    wait: Duration,
    most: Duration,
}

impl Window {
    fn new(backoff: &Backoff) -> Self {
        let spread = u64::try_from(backoff.spread.as_millis()).unwrap_or(0);
        let offset = u64::from(std::process::id()).checked_rem(spread);
        Self {
            deadline: Instant::now() + backoff.total,
            wait: backoff.first + Duration::from_millis(offset.unwrap_or(0)),
            most: backoff.most,
        }
    }

    /// The next wait, cut to the deadline, or `None` after the deadline.
    fn next_wait(&mut self) -> Option<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let wait = self.wait.min(left);
        self.wait = (self.wait * 2).min(self.most);
        Some(wait)
    }
}

#[cfg(test)]
mod tests;
