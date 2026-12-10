//! Control replies on the container shim's host socket.

use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
};
#[cfg(target_os = "linux")]
use std::{
    mem::{size_of, zeroed},
    os::fd::AsRawFd,
};

const REPLY_LIMIT: u64 = 4096;

/// The host's answer to one shim connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// The host admitted the channel and served it until the reply ended.
    Admitted,
    /// The host refused the channel with this stable code.
    Refused(String),
    /// The root host refused a retired shim and supplied the current release pin.
    Upgrade(String),
}

fn is_closed(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

fn read_reply(stream: &UnixStream) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    let read = stream.take(REPLY_LIMIT).read_to_end(&mut text);
    // A host that closes with a late shim message unread resets the connection after
    // the queued reply line. The complete line is still the answer.
    if let Err(error) = read
        && !(is_closed(&error) && text.contains(&b'\n'))
    {
        return Err(error);
    }
    if text.is_empty() {
        let message = "Checklist container host closed without a reply";
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, message));
    }
    Ok(text)
}

/// Read the host's reply and wait until the host closes the socket.
pub fn wait(stream: &UnixStream) -> io::Result<Reply> {
    let text = read_reply(stream)?;
    let mut lines = text.split(|byte| *byte == b'\n');
    let line = lines.next().unwrap_or_default();
    let value: Value = serde_json::from_slice(line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed host reply"))?;
    if value == json!({"admitted":true}) {
        return Ok(Reply::Admitted);
    }
    match value["refused"].as_str() {
        Some(code) if value.as_object().is_some_and(|reply| reply.len() == 1) => {
            #[cfg(target_os = "linux")]
            if code == "UNKNOWN_SHIM"
                && let Some(digest) = lines.next().and_then(|line| std::str::from_utf8(line).ok())
                && is_pin(digest)
                && root_host_peer(stream)
            {
                return Ok(Reply::Upgrade(digest.to_owned()));
            }
            Ok(Reply::Refused(code.to_owned()))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed host reply",
        )),
    }
}

/// Send the legacy first reply line and an optional current-release pin on its own line.
pub fn send(mut stream: &UnixStream, refused: Option<&str>, pin: Option<&str>) -> io::Result<()> {
    let reply = match refused {
        None => json!({"admitted":true}),
        Some(code) => json!({"refused":code}),
    };
    let mut line = serde_json::to_vec(&reply)?;
    line.push(b'\n');
    if refused == Some("UNKNOWN_SHIM")
        && let Some(pin) = pin
    {
        line.extend_from_slice(pin.as_bytes());
        line.push(b'\n');
    }
    stream.write_all(&line)
}

#[cfg(target_os = "linux")]
fn is_pin(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(target_os = "linux")]
fn root_host_peer(stream: &UnixStream) -> bool {
    // SAFETY: the kernel writes a ucred into a buffer of exactly that size.
    unsafe {
        let mut peer: libc::ucred = zeroed();
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut len,
        ) == 0
            && len as usize == size_of::<libc::ucred>()
            && (peer.pid, peer.uid, peer.gid) == (0, 0, 0)
    }
}

#[cfg(all(target_os = "linux", test))]
mod tests {
    use super::{Reply, UnixStream, wait};

    #[test]
    #[ignore = "requires a synthetic root peer outside the test process PID namespace"]
    fn outside_root_peer_returns_upgrade() {
        let path = std::env::var_os("CHECKLIST_TEST_UPGRADE_SOCKET").unwrap();
        let socket = UnixStream::connect(std::path::Path::new(&path)).unwrap();
        assert_eq!(wait(&socket).unwrap(), Reply::Upgrade("a".repeat(64)));
    }
}
