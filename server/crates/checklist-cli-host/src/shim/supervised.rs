mod app_signer;
mod event_log;
mod lifecycle;
mod native_host;
mod peer;
mod permissions;
mod signature;
mod socket;

use std::{
    ffi::OsStr,
    fs, io,
    os::{
        fd::{IntoRawFd, RawFd},
        unix::{ffi::OsStringExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};
use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};

pub use app_signer::app_signer_peer;
pub use event_log::log_event;
pub use lifecycle::control as supervise_control;
pub use native_host::{
    bind_supervisor, provisioning_request, spawn, verify_host_thread, write_mode,
};
pub use peer::{PeerPin, pin_digest, socket_pin};
pub use permissions::{protected_path, reject_extended_acl};

pub const CLI_PATH: &str = "/Library/ChecklistMachine/checklist";
pub const SOCKET_PATH: &str = "/Library/ChecklistMachine/supervisor.sock";
pub const ADMITTED: u8 = 1;
pub const PENDING_PROOF: u8 = 2;
pub const SHARED_PROOF: u8 = 3;
pub const CLI_ADMITTED: u8 = 4;

pub(super) enum Mode {
    Pending,
    Shared,
    Direct,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedProcess {
    pub pid: i32,
    pub started: (u64, u64),
    pub uid: u32,
    pub gid: u32,
    pub executable: PathBuf,
    pub code_hash: [u8; 20],
}

/// Pin a kernel process generation and require its active signature to match
/// the protected on-disk product. Never use caller-supplied process metadata.
pub fn signed_process(pid: i32, path: &Path) -> io::Result<SignedProcess> {
    let refused = || io::Error::other("unverified signed Checklist process");
    if path != Path::new(CLI_PATH) {
        return Err(refused());
    }
    protected_path(path, false)?;
    let mut first = process(pid)?;
    if first.executable != path {
        return Err(refused());
    }
    let code_hash = signature::hash(pid, path).ok_or_else(refused)?;
    if first != process(pid)? {
        return Err(refused());
    }
    first.code_hash = code_hash;
    Ok(first)
}

/// Verify the observed process owns the kernel connection and the expected signed image.
/// Call from the privileged endpoint, which can inspect the peer's descriptor table.
pub fn signed_socket_peer(socket: &UnixStream, path: &Path) -> io::Result<SignedProcess> {
    let credentials = socket.peer_cred()?;
    let pid = credentials.pid().unwrap_or_default();
    socket::check_holder(socket, pid)?;
    let process = signed_process(pid, path)?;
    if credentials.uid() != process.uid || credentials.gid() != process.gid {
        return Err(io::Error::other("Mac socket credentials changed"));
    }
    socket::check_holder(socket, pid)?;
    if socket.peer_cred()? != credentials || process.started != self::process(pid)?.started {
        return Err(io::Error::other("Mac socket peer changed"));
    }
    Ok(process)
}

/// Check the admitted workload side of the connection from a privileged peer.
/// The provider must independently attest continuous descriptor isolation.
pub fn isolated_workload_peer(socket: &UnixStream) -> io::Result<SignedProcess> {
    let peer = signed_socket_peer(socket, Path::new(CLI_PATH))?;
    socket::check_exclusive_holder(socket, peer.pid)?;
    if peer != signed_socket_peer(socket, Path::new(CLI_PATH))? {
        return Err(io::Error::other(
            "Mac workload peer changed during enumeration",
        ));
    }
    Ok(peer)
}

fn process(pid: i32) -> io::Result<SignedProcess> {
    let refused = || io::Error::other("Checklist process identity unavailable");
    if pid <= 1 {
        return Err(refused());
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    let mut executable = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: Both calls have writable buffers of the supplied size.
    let (read, path_bytes) = unsafe {
        (
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            ),
            libc::proc_pidpath(pid, executable.as_mut_ptr().cast(), executable.len() as u32),
        )
    };
    if read != size || path_bytes <= 0 {
        return Err(refused());
    }
    // SAFETY: proc_pidinfo initialized the complete proc_bsdinfo.
    let info = unsafe { info.assume_init() };
    let path_end = executable
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(refused)?;
    if info.pbi_pid != pid as u32 || info.pbi_start_tvsec == 0 || path_end == 0 {
        return Err(refused());
    }
    Ok(SignedProcess {
        pid,
        started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        uid: info.pbi_uid,
        gid: info.pbi_gid,
        executable: PathBuf::from(std::ffi::OsString::from_vec(
            executable[..path_end].to_vec(),
        )),
        code_hash: [0; 20],
    })
}

pub(super) fn verify_supervisor(socket: &UnixStream) -> io::Result<()> {
    let credentials = socket.peer_cred()?;
    let path = socket.peer_addr()?;
    if credentials.uid() != 0 || path.as_pathname() != Some(Path::new(SOCKET_PATH)) {
        return Err(io::Error::other("unverified Mac supervisor socket"));
    }
    let parent = Path::new(SOCKET_PATH)
        .parent()
        .expect("fixed Mac supervisor directory");
    protected_path(parent, true)?;
    let observed = signed_process(credentials.pid().unwrap_or_default(), Path::new(CLI_PATH))?;
    if observed.uid != credentials.uid() || observed.gid != credentials.gid() {
        return Err(io::Error::other("Mac supervisor credentials changed"));
    }
    Ok(())
}

pub(super) async fn connect_and_exec(
    origin: &str,
    tool_timeout: u32,
) -> io::Result<(UnixStream, Mode)> {
    let socket = UnixStream::connect(SOCKET_PATH).await?;
    let (socket, mode) = trusted_mode(socket).await?;
    mode_stream(socket, mode, origin, tool_timeout, std::env::vars_os())
}

async fn trusted_mode(mut socket: UnixStream) -> io::Result<(UnixStream, u8)> {
    verify_supervisor(&socket)?;
    let mode = timeout(std::time::Duration::from_secs(5), socket.read_u8()).await??;
    verify_supervisor(&socket)?;
    Ok((socket, mode))
}

fn mode_stream(
    socket: UnixStream,
    mode: u8,
    origin: &str,
    tool_timeout: u32,
    environment: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> io::Result<(UnixStream, Mode)> {
    match mode {
        PENDING_PROOF => Ok((socket, Mode::Pending)),
        SHARED_PROOF => Ok((socket, Mode::Shared)),
        // The protected launcher already supplied a clean environment.
        // Preserve the audit generation checked by the supervisor.
        CLI_ADMITTED => {
            verify_direct_environment(environment)?;
            private_descriptors()?;
            Ok((socket, Mode::Direct))
        }
        ADMITTED => reexec(socket, origin, tool_timeout).map(|socket| (socket, Mode::Direct)),
        _ => Err(io::Error::other(
            "Mac supervisor declined this conversation",
        )),
    }
}

fn verify_direct_environment(
    environment: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> io::Result<()> {
    for (key, value) in environment {
        let valid = match key.to_str() {
            Some("HOME") => Path::new(&value).is_absolute(),
            Some("PATH") => value == OsStr::new("/usr/bin:/bin"),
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

fn reexec(socket: UnixStream, origin: &str, tool_timeout: u32) -> io::Result<UnixStream> {
    let socket = socket.into_std()?;
    let fd = socket.into_raw_fd();
    let error = exec_shim(fd, origin, tool_timeout);
    // SAFETY: the stream relinquished this descriptor. On exec failure we own it.
    unsafe { libc::close(fd) };
    Err(error)
}

fn exec_shim(fd: RawFd, origin: &str, tool_timeout: u32) -> io::Error {
    if fd < 3 {
        return io::Error::other("expected a dedicated Mac broker descriptor");
    }
    if let Err(error) = private_descriptors() {
        return error;
    }
    let mut command = Command::new(CLI_PATH);
    command
        .env_clear()
        .env("CHECKLIST_BROKER_FD", fd.to_string())
        .args([
            "--server",
            origin,
            "mcp",
            "--supervised",
            "--tool-timeout-secs",
        ])
        .arg(tool_timeout.to_string());
    // SAFETY: fcntl is async-signal-safe. No captured allocation is used.
    unsafe { command.pre_exec(move || inherit(fd)) };
    command.exec()
}

/// Mark ambient descriptors private before selecting exactly one inherited stream.
pub fn private_descriptors() -> io::Result<()> {
    for entry in fs::read_dir("/dev/fd")? {
        let entry = entry?;
        let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<RawFd>().ok())
        else {
            continue;
        };
        if fd >= 3 {
            mark_private(fd)?;
        }
    }
    Ok(())
}

fn mark_private(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl sets one descriptor's flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EBADF) {
        return Ok(());
    }
    Err(error)
}

/// Select one dedicated descriptor for the immediately following exec.
///
/// # Safety
/// Call only in the exec setup of the process transferring ownership of this fd.
pub unsafe fn inherit(fd: RawFd) -> io::Result<()> {
    // SAFETY: the caller owns this descriptor and is about to exec.
    if fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[tokio::test]
    async fn mac_supervisor_shim_rejects_an_unnamed_inherited_endpoint() {
        let (inherited, _peer) = UnixStream::pair().unwrap();
        assert!(verify_supervisor(&inherited).is_err());
    }

    #[tokio::test]
    async fn mac_codex_exec_forged_admission_is_refused_before_the_mode_byte() {
        use tokio::io::AsyncWriteExt;
        let (shim, mut unauthenticated) = UnixStream::pair().unwrap();
        unauthenticated.write_u8(CLI_ADMITTED).await.unwrap();
        assert!(trusted_mode(shim).await.is_err());
        assert!(
            verify_direct_environment([("DYLD_INSERT_LIBRARIES".into(), "/fixture".into())])
                .is_err()
        );
        assert!(verify_direct_environment([("PATH".into(), "/fixture".into())]).is_err());
    }

    fn audit_token(stream: &UnixStream) -> [u32; 8] {
        let mut value = [0_u32; 8];
        let mut len = size_of_val(&value) as libc::socklen_t;
        // SAFETY: The socket is live and the output buffers are writable.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERTOKEN,
                value.as_mut_ptr().cast(),
                &mut len,
            )
        };
        assert_eq!(result, 0);
        assert_eq!(len as usize, size_of_val(&value));
        value
    }

    #[tokio::test]
    async fn mac_codex_exec_direct_admission_preserves_the_kernel_audit_generation() {
        use super::super::{Channel, PROTOCOL, initialize};
        use serde_json::json;
        let (shim, supervisor) = UnixStream::pair().unwrap();
        let initial = audit_token(&supervisor);
        assert_eq!(initial[5], std::process::id());
        let original = socket_pin(&shim).unwrap();
        let (shim, mode) = mode_stream(
            shim,
            CLI_ADMITTED,
            "https://checklist.example.test",
            60,
            [
                ("HOME".into(), "/fixture/home".into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
            ],
        )
        .unwrap();
        assert!(matches!(mode, Mode::Direct));
        assert_eq!(socket_pin(&shim).unwrap(), original);
        assert_eq!(audit_token(&supervisor), initial);
        let mut channel =
            Channel::from_supervised_stream(shim, "https://checklist.example.test", mode);
        let start = json!({"params":{"protocolVersion":PROTOCOL}});
        let capabilities = initialize(&start, json!(1), &mut false, Some(&channel)).unwrap();
        assert!(
            capabilities["result"]["capabilities"]
                .get("resources")
                .is_none()
        );
        let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        let reply = json!({"jsonrpc":"2.0","id":2,"result":{"tools":[]}});
        let broker = fixture_ready_broker(supervisor, &reply);
        let (result, ()) = tokio::join!(channel.exchange(&request), broker);
        assert_eq!(result.unwrap(), reply);
    }

    async fn fixture_ready_broker(supervisor: UnixStream, reply: &serde_json::Value) {
        use checklist_client::commands::mcp::channel::{read_value, write_frame};
        use serde_json::json;
        use tokio::io::BufReader;
        let (reader, mut writer) = supervisor.into_split();
        let mut reader = BufReader::new(reader);
        let hello = read_value(&mut reader).await.unwrap();
        assert_eq!(hello, json!({"origin":"https://checklist.example.test"}));
        write_frame(&mut writer, &json!({"ready":true}))
            .await
            .unwrap();
        let request = read_value(&mut reader).await.unwrap();
        assert_eq!(request["method"], "tools/list");
        write_frame(&mut writer, reply).await.unwrap();
    }

    #[test]
    fn mac_supervisor_shim_reports_the_acknowledged_command_on_eof() {
        use serde_json::json;
        use uuid::Uuid;

        let command = Uuid::from_u128(7);
        let request = json!({"id":1});
        let end = io::Error::new(io::ErrorKind::UnexpectedEof, "fixture broker EOF");
        let (reply, close) =
            super::super::exchange_outcome(&request, Err(end), false, Some(command)).unwrap();
        let expected = checklist_client::commands::mcp::unknown_outcome(json!(1), command);
        assert_eq!(reply, Some(expected));
        assert!(close);
    }

    #[test]
    fn mac_supervisor_cloexec_selects_only_the_broker_descriptor() {
        let (broker, other) = std::os::unix::net::UnixStream::pair().unwrap();
        let (target, ambient) = (broker.as_raw_fd(), other.as_raw_fd());
        private_descriptors().unwrap();
        // SAFETY: both descriptors are live and private to this test.
        unsafe {
            assert_eq!(libc::fcntl(target, libc::F_GETFD), libc::FD_CLOEXEC);
            assert_eq!(libc::fcntl(ambient, libc::F_GETFD), libc::FD_CLOEXEC);
            // This exercises the exec setup in isolation, with no child started.
            inherit(target).unwrap();
            assert_eq!(libc::fcntl(target, libc::F_GETFD), 0);
            assert_eq!(libc::fcntl(ambient, libc::F_GETFD), libc::FD_CLOEXEC);
            assert_eq!(libc::fcntl(target, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        }
    }
}
