use super::Channel;
use anyhow::{Result, ensure};
use std::{
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::PathBuf,
    time::Duration,
};

#[cfg(target_os = "macos")]
const ROOT: &str = "/Library/ChecklistMachine";
#[cfg(target_os = "linux")]
const ROOT: &str = "/run/checklist-machine";

fn endpoint(channel: Channel) -> Result<PathBuf> {
    let root = std::path::Path::new(ROOT);
    let path = root.join(format!("{}.sock", channel.name()));
    let dir = root.symlink_metadata()?;
    let socket = path.symlink_metadata()?;
    ensure!(
        dir.is_dir() && dir.uid() == 0 && dir.mode() & 0o022 == 0 && root.canonicalize()? == root,
        "untrusted machine directory"
    );
    // SAFETY: geteuid has no arguments or pointer preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        uid != 0
            && socket.file_type().is_socket()
            && socket.uid() == uid
            && socket.mode() & 0o7777 == 0o600,
        "wrong socket owner"
    );
    Ok(path)
}

pub(super) fn connect(channel: Channel) -> Result<UnixStream> {
    let stream = UnixStream::connect(endpoint(channel)?)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    verify(&stream, channel)?;
    Ok(stream)
}

pub(super) fn verify(stream: &UnixStream, channel: Channel) -> Result<()> {
    let path = endpoint(channel)?;
    ensure!(
        stream.peer_addr()?.as_pathname() == Some(path.as_path()),
        "wrong peer address"
    );
    use std::os::fd::AsRawFd;
    verify_peer(stream.as_raw_fd())
}

#[cfg(target_os = "linux")]
fn verify_peer(fd: i32) -> Result<()> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: both pointers are valid for the specified SO_PEERCRED size.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut len,
        )
    };
    ensure!(
        status == 0 && len as usize == size_of::<libc::ucred>() && peer.uid == 0 && peer.pid > 1,
        "unverified machine peer"
    );
    // The socket lives in a canonical, root-only writable directory and
    // SO_PEERCRED authenticates the root listener even on hidepid mounts.
    Ok(())
}

#[cfg(checklist_mac_bundle)]
fn verify_peer(fd: i32) -> Result<()> {
    unsafe extern "C" {
        fn checklist_machine_peer(fd: i32) -> i32;
    }
    // SAFETY: the owned socket stays open for this synchronous call.
    ensure!(
        unsafe { checklist_machine_peer(fd) } == 1,
        "unverified signed machine peer"
    );
    Ok(())
}

#[cfg(all(target_os = "macos", not(checklist_mac_bundle)))]
fn verify_peer(_: i32) -> Result<()> {
    anyhow::bail!("signed app required")
}

pub(super) fn proposal(_: &UnixStream) -> Result<Vec<u8>> {
    // Pairing sockets consume a one-use approval only after owner confirmation.
    // Read the public proposal separately from the protected machine directory.
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::path::Path::new(ROOT).join("pairing.json");
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    ensure!(
        info.is_file() && info.uid() == 0 && info.mode() & 0o022 == 0 && info.nlink() == 1,
        "unverified pairing intent"
    );
    let mut bytes = vec![];
    file.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "oversized proposal");
    Ok(bytes)
}
