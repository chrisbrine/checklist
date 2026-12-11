use super::{FRAME_BYTES, IO_TIME, check_directory, read_frame, require_root};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};
use tokio::{io::AsyncWriteExt, net::UnixStream, time::timeout};

/// Fleet supplies private input and output on inherited descriptors 3 and 4.
pub async fn run_browser_admin_client(socket: &Path) -> io::Result<()> {
    let mut input = Vec::new();
    File::open("/proc/self/fd/3")?
        .take(FRAME_BYTES + 1)
        .read_to_end(&mut input)?;
    if input.len() > FRAME_BYTES as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "browser admin frame exceeds limit",
        ));
    }
    let mut output = OpenOptions::new().write(true).open("/proc/self/fd/4")?;
    let reply = timeout(IO_TIME, exchange(socket, &input)).await??;
    output.write_all(&reply)?;
    output.flush()?;
    if serde_json::from_slice::<serde_json::Value>(&reply)
        .is_ok_and(|value| value["version"] == 1 && value["ok"] == true)
    {
        Ok(())
    } else {
        Err(io::Error::other("browser admin operation refused"))
    }
}

async fn exchange(socket: &Path, request: &[u8]) -> io::Result<Vec<u8>> {
    let (local, _) = UnixStream::pair()?;
    require_root(&local)?;
    let uid = checked_socket_uid(socket)?;
    let mut stream = UnixStream::connect(socket).await?;
    if stream.peer_cred()?.uid() != uid {
        return Err(io::Error::other("invalid browser admin server identity"));
    }
    stream.write_all(request).await?;
    stream.shutdown().await?;
    read_frame(&mut stream).await
}

fn checked_socket_uid(socket: &Path) -> io::Result<u32> {
    let metadata = fs::symlink_metadata(socket)?;
    let uid = metadata.uid();
    let parent = socket
        .parent()
        .ok_or_else(|| io::Error::other("invalid browser admin path"))?;
    if !socket.is_absolute()
        || !metadata.file_type().is_socket()
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err(io::Error::other("invalid browser admin socket"));
    }
    check_directory(parent, uid)?;
    Ok(uid)
}
