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
            fs::{OpenOptionsExt, PermissionsExt},
            net::UnixStream,
        },
    },
};
use uuid::Uuid;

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
    workspace: &OwnedFd,
    user: (u32, u32),
    length: u64,
    budget_ms: u64,
) -> io::Result<(tokio::net::UnixStream, String)> {
    let reservation = super::FILE_STAGES
        .clone()
        .try_acquire_owned()
        .map_err(io::Error::other)?;
    let id = Uuid::new_v4();
    let (host, helper) = UnixStream::pair()?;
    host.set_nonblocking(true)?;
    let host = tokio::net::UnixStream::from_std(host)?;
    let mut input = unnamed_output()?;
    let job = Job::Receive(Request {
        user,
        budget_ms,
        length,
        id,
    });
    serde_json::to_writer(&mut input, &job).map_err(io::Error::other)?;
    input.rewind()?;
    let socket = File::from(OwnedFd::from(helper));
    let child = spawn(Some(workspace), input, &socket, unnamed_output()?, false)?;
    drop(socket);
    wait::retain_until_exit(child, reservation);
    Ok((host, name(id)))
}

pub(super) fn run(request: &Request, mut socket: File) -> io::Result<Report> {
    // SAFETY: the parent supplied the workspace descriptor, reserved for this helper.
    let workspace = unsafe { OwnedFd::from_raw_fd(WORKSPACE_FD) };
    receive(&workspace, request, &mut socket)?;
    socket.write_all(&[1])?;
    Ok(Report::Received)
}

fn receive(workspace: &OwnedFd, request: &Request, socket: &mut impl Read) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_CLOEXEC)
        .open(descriptor_path(workspace))?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    let bytes = io::copy(&mut socket.take(request.length), &mut file)?;
    let mut commit = [0];
    socket.read_exact(&mut commit)?;
    if bytes != request.length || commit != [1] {
        return Err(access());
    }
    file.sync_data()?;
    mark_broker_attachment(&file, request.id)?;
    publish(workspace, &file, request.id)
}

fn publish(workspace: &OwnedFd, file: &File, id: Uuid) -> io::Result<()> {
    let source = CString::new(descriptor_path(file).as_os_str().as_encoded_bytes())?;
    let name = CString::new(name(id))?;
    // SAFETY: the source names our live unnamed file. The single-component destination
    // is relative to the proved directory. linkat fails if any entry has that name.
    let result = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            workspace.as_raw_fd(),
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
    fn receive_publishes_private_file_only_after_commit_and_never_replaces() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let workspace: OwnedFd = File::open(&fixture.workspace).unwrap().into();
        let request = Request {
            user: (1000, 1000),
            budget_ms: 1000,
            length: 4,
            id: Uuid::new_v4(),
        };
        let path = fixture.workspace.join(name(request.id));
        assert!(receive(&workspace, &request, &mut b"data".as_slice()).is_err());
        assert!(!path.exists());
        receive(&workspace, &request, &mut b"data\x01".as_slice()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"data");
        let root = File::open(&fixture.workspace).unwrap();
        assert!(checklist_cli_capture::is_broker_attachment(&root, &name(request.id)).unwrap());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(receive(&workspace, &request, &mut b"evil\x01".as_slice()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"data");
    }
}
