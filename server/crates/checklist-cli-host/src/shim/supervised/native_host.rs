use super::{CLI_PATH, SOCKET_PATH, SignedProcess, inherit};
use checklist_client::commands::{BrokerBinding, ConversationProofTarget, mcp::host_thread};
use serde_json::json;
use std::{
    fs, io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    io::Interest,
    net::{UnixListener, UnixStream},
    time::{Instant, timeout_at},
};

pub async fn write_mode(
    channel: &UnixStream,
    mode: u8,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    timeout_at(
        deadline,
        channel.async_io(Interest::WRITABLE, || {
            check()?;
            if Instant::now() >= deadline {
                return Err(io::Error::other("Mac supervisor admission expired"));
            }
            let byte = [mode];
            // SAFETY: the stream owns the descriptor and byte is a live buffer.
            let count = unsafe { libc::send(channel.as_raw_fd(), byte.as_ptr().cast(), 1, 0) };
            if count == 1 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }),
    )
    .await?
}

fn host_command(origin: &str, control: OwnedFd) -> Command {
    let mut command = Command::new(CLI_PATH);
    command
        .args(["--server", origin, "host"])
        .env_clear()
        .stdin(Stdio::from(control))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

pub fn spawn(channel: &UnixStream, origin: &str) -> io::Result<(UnixStream, Worker)> {
    use std::os::unix::process::CommandExt;

    let (control, child_end) = std::os::unix::net::UnixStream::pair()?;
    control.set_nonblocking(true)?;
    let fd = channel.as_raw_fd();
    let mut command = host_command(origin, child_end.into());
    // SAFETY: the channel stays open until spawn returns. All unrelated
    // supervisor descriptors have CLOEXEC and stdin is the private socket.
    unsafe { command.pre_exec(move || inherit(fd)) };
    let child = Worker(command.spawn()?);
    Ok((UnixStream::from_std(control)?, child))
}

pub struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct SocketPath<'a>(&'a Path);

impl<'a> SocketPath<'a> {
    fn prepare(path: &'a Path) -> io::Result<Self> {
        // The protected provisioning lease excludes earlier supervisors.
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == 0 => {
                fs::remove_file(path)?;
            }
            Ok(_) => return Err(io::Error::other("unexpected Mac supervisor socket path")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(Self(path))
    }
}

impl Drop for SocketPath<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

pub fn bind_supervisor() -> io::Result<(SocketPath<'static>, UnixListener)> {
    let path = SocketPath::prepare(Path::new(SOCKET_PATH))?;
    let listener = UnixListener::bind(SOCKET_PATH)?;
    fs::set_permissions(SOCKET_PATH, fs::Permissions::from_mode(0o666))?;
    Ok((path, listener))
}

pub fn provisioning_request(
    channel: &UnixStream,
    (shim, peer): (&SignedProcess, serde_json::Value),
    workspace: &Path,
    binding: &BrokerBinding,
    pending: Option<&ConversationProofTarget>,
) -> io::Result<serde_json::Value> {
    let workspace = workspace
        .to_str()
        .ok_or_else(|| io::Error::other("Mac workspace path is not valid UTF-8"))?;
    Ok(json!({
        "kind":"serve",
        "channel_fd":channel.as_raw_fd(),
        "peer_uid":shim.uid,
        "peer_pid":shim.pid,
        "mac_peer":peer,
        "binding":binding,
        "workspace_path":workspace,
        "pending_proof":pending,
    }))
}

pub fn verify_host_thread(method: &str, expected: &str, frame: &[u8]) -> std::io::Result<()> {
    if matches!(
        method,
        "initialize" | "notifications/initialized" | "ping" | "tools/list"
    ) || host_thread(frame)
        .ok()
        .flatten()
        .is_some_and(|id| id.to_string() == expected)
    {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "MCP call has an unexpected native thread",
        ))
    }
}

pub(super) fn verify_direct_environment(
    environment: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> io::Result<()> {
    for (key, value) in environment {
        let valid = match key.to_str() {
            Some("HOME") => std::path::Path::new(&value).is_absolute(),
            Some("PATH") => value == std::ffi::OsStr::new("/usr/bin:/bin"),
            _ => false,
        };
        if !valid {
            return Err(io::Error::other(
                "unexpected environment for direct Mac Codex shim",
            ));
        }
    }
    Ok(())
}

impl crate::shim::Channel {
    pub(in crate::shim) fn from_supervised_stream(
        socket: tokio::net::UnixStream,
        origin: &str,
        mode: super::Mode,
    ) -> Self {
        if matches!(mode, super::Mode::Local) {
            return Self::from_container_stream(socket, origin, true);
        }
        let mut channel = Self::from_verified_stream(socket, origin);
        channel.pending_proof = matches!(mode, super::Mode::Pending);
        channel.shared_proof = matches!(mode, super::Mode::Shared);
        channel.challenge_proof = matches!(mode, super::Mode::Shared);
        channel.resources = !matches!(mode, super::Mode::Direct);
        channel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mac_supervisor_worker_has_no_key_bearer_or_workload_environment() {
        let (_local, child) = std::os::unix::net::UnixStream::pair().unwrap();
        let command = host_command("https://checklist.example.test", child.into());
        assert_eq!(command.get_program(), CLI_PATH);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--server", "https://checklist.example.test", "host"]
        );
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn mac_codex_exec_rejects_data_requests_outside_the_observed_thread() {
        let thread = uuid::Uuid::new_v4();
        let call = |method, host_thread, arg_thread| {
            serde_json::to_vec(&serde_json::json!({
                "method": method,
                "params": {
                    "_meta": {"threadId": host_thread},
                    "arguments": {"threadId": arg_thread},
                },
            }))
            .unwrap()
        };
        let sibling = uuid::Uuid::new_v4();
        let expected = thread.to_string();
        let missing = br#"{"params":{}}"#;
        let verify = verify_host_thread;
        for method in [
            "tools/call",
            "resources/read",
            "resources/list",
            "resources/templates/list",
            "prompts/get",
            "prompts/list",
            "unknown",
        ] {
            assert!(verify(method, &expected, &call(method, thread, sibling)).is_ok());
            assert!(verify(method, &expected, &call(method, sibling, thread)).is_err());
            assert!(verify(method, &expected, missing).is_err());
        }
        for method in [
            "initialize",
            "notifications/initialized",
            "ping",
            "tools/list",
        ] {
            assert!(verify(method, &expected, missing).is_ok());
        }
    }
}
