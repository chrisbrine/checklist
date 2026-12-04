mod permissions;
mod signature;
mod socket;

use std::{
    fs, io,
    os::{
        fd::{IntoRawFd, RawFd},
        unix::{ffi::OsStringExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};
use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};

pub use permissions::{protected_path, reject_extended_acl};

pub const CLI_PATH: &str = "/Applications/Checklist.app/Contents/MacOS/checklist";
pub const SOCKET_PATH: &str = "/Library/ChecklistMachine/supervisor.sock";
pub const ADMITTED: u8 = 1;
pub const PENDING_PROOF: u8 = 2;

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
    if !path.starts_with("/Applications/Checklist.app/Contents/MacOS") {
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

pub(super) async fn connect_and_exec(origin: &str, tool_timeout: u32) -> io::Result<UnixStream> {
    let mut socket = UnixStream::connect(SOCKET_PATH).await?;
    verify_supervisor(&socket)?;
    let mode = timeout(std::time::Duration::from_secs(5), socket.read_u8()).await??;
    verify_supervisor(&socket)?;
    match mode {
        PENDING_PROOF => Ok(socket),
        ADMITTED => reexec(socket, origin, tool_timeout),
        _ => Err(io::Error::other(
            "Mac supervisor declined this conversation",
        )),
    }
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
