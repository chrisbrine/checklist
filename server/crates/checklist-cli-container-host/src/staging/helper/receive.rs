//! The helper publishes an attachment as the admitted workspace user.

use super::{Job, Report, WORKSPACE_FD, access, spawn, unnamed_output, wait};
use crate::contained::descriptor_path;
use checklist_cli_capture::mark_broker_attachment;
use checklist_client::commands::mcp::channel::WORKSPACE_ATTACHMENT_PREFIX;
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
        },
    },
};
use uuid::Uuid;

const SUBDIR: &str = "checklist-attachments";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) user: (u32, u32),
    pub(super) budget_ms: u64,
    length: u64,
    id: Uuid,
}

fn name(id: Uuid) -> String {
    format!("{WORKSPACE_ATTACHMENT_PREFIX}{id}")
}

pub(crate) fn open_attachment(
    base: &OwnedFd,
    user: (u32, u32),
    length: u64,
    budget_ms: u64,
) -> io::Result<(tokio::net::UnixStream, String)> {
    let reservation = super::FILE_STAGES
        .clone()
        .try_acquire_owned()
        .map_err(io::Error::other)?;
    let id = Uuid::new_v4();
    let request = Request {
        user,
        budget_ms,
        length,
        id,
    };
    let (host, helper) = UnixStream::pair()?;
    host.set_nonblocking(true)?;
    let host = tokio::net::UnixStream::from_std(host)?;
    let mut input = unnamed_output()?;
    serde_json::to_writer(&mut input, &Job::Receive(request)).map_err(io::Error::other)?;
    input.rewind()?;
    let socket = File::from(OwnedFd::from(helper));
    let child = spawn(Some(base), input, &socket, unnamed_output()?, false)?;
    drop(socket);
    wait::retain_until_exit(child, reservation);
    Ok((host, name(id)))
}

pub(super) fn run(request: &Request, mut socket: File) -> io::Result<Report> {
    // SAFETY: the parent supplied the base directory descriptor, reserved for this helper.
    let base = unsafe { OwnedFd::from_raw_fd(WORKSPACE_FD) };
    receive(&base, request, &mut socket)?;
    socket.write_all(&[1])?;
    Ok(Report::Received)
}

fn open_private_subdir(base: &OwnedFd, user: (u32, u32)) -> io::Result<OwnedFd> {
    let subdir = CString::new(SUBDIR)?;
    // SAFETY: `base` is an open directory FD and `subdir` is a NUL-terminated single name.
    if unsafe { libc::mkdirat(base.as_raw_fd(), subdir.as_ptr(), 0o700) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `base` is an open directory FD and `subdir` is a valid C string.
    let fd = unsafe { libc::openat(base.as_raw_fd(), subdir.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let dir = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let meta = dir.metadata()?;
    if !meta.file_type().is_dir() || (meta.uid(), meta.gid()) != user {
        return Err(access());
    }
    dir.set_permissions(Permissions::from_mode(0o700))?;
    Ok(dir.into())
}

fn receive(base: &OwnedFd, request: &Request, socket: &mut impl Read) -> io::Result<()> {
    let dir = open_private_subdir(base, request.user)?;
    let mut file = OpenOptions::new()
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_CLOEXEC)
        .open(descriptor_path(&dir))?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    let bytes = io::copy(&mut socket.take(request.length), &mut file)?;
    let mut commit = [0];
    socket.read_exact(&mut commit)?;
    if bytes != request.length || commit != [1] {
        return Err(access());
    }
    file.sync_data()?;
    if let Err(err) = mark_broker_attachment(&file, request.id)
        && err.raw_os_error() != Some(libc::EOPNOTSUPP)
    {
        return Err(err);
    }
    publish(&dir, &file, request.id)
}

fn publish(dir: &OwnedFd, file: &File, id: Uuid) -> io::Result<()> {
    let source = CString::new(descriptor_path(file).as_os_str().as_encoded_bytes())?;
    let name = CString::new(name(id))?;
    // SAFETY: the source names our live unnamed file. The single-component destination
    // is relative to the proved directory. linkat fails if any entry has that name.
    let result = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::staging::helper::tests::Fixture;
    use std::fs;

    #[test]
    fn receive_publishes_private_file_and_refuses_symlinks() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let base: OwnedFd = File::open(&fixture.workspace).unwrap().into();
        let meta = fs::metadata(&fixture.workspace).unwrap();
        let req = Request {
            user: (meta.uid(), meta.gid()),
            budget_ms: 1000,
            length: 4,
            id: Uuid::new_v4(),
        };
        let (dir, path) = (
            fixture.workspace.join(SUBDIR),
            fixture.workspace.join(SUBDIR).join(name(req.id)),
        );
        assert!(receive(&base, &req, &mut b"data".as_slice()).is_err() && !path.exists());
        receive(&base, &req, &mut b"data\x01".as_slice()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"data");
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            checklist_cli_capture::is_broker_attachment(&File::open(&dir).unwrap(), &name(req.id))
                .unwrap()
        );
        assert!(
            receive(&base, &req, &mut b"evil\x01".as_slice()).is_err()
                && fs::read(&path).unwrap() == b"data"
        );
        let link_fixture = Fixture::new().unwrap();
        let target = link_fixture.workspace.join("elsewhere");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, link_fixture.workspace.join(SUBDIR)).unwrap();
        let link_base: OwnedFd = File::open(&link_fixture.workspace).unwrap().into();
        assert!(receive(&link_base, &req, &mut b"data\x01".as_slice()).is_err());
    }
}
