use std::{
    ffi::{CString, c_void},
    fs, io,
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

const EXTENDED_ACL: libc::c_int = 0x100;

unsafe extern "C" {
    fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut c_void;
    fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut c_void;
    fn acl_free(acl: *mut c_void) -> libc::c_int;
}

/// Reject writable ancestors, symlinks and extended ACLs on protected products
/// and provisioning. The system admin group is trusted only on /Applications.
pub fn protected_path(path: &Path, directory: bool) -> io::Result<()> {
    for (index, component) in path.ancestors().enumerate() {
        let metadata = fs::symlink_metadata(component)?;
        let right_type = if directory || index > 0 {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        let writable = if component == Path::new("/Applications") && metadata.gid() == 80 {
            0o002
        } else {
            0o022
        };
        if !right_type || metadata.uid() != 0 || metadata.mode() & writable != 0 {
            return Err(unprotected());
        }
        let name = CString::new(component.as_os_str().as_bytes()).map_err(io::Error::other)?;
        // SAFETY: name has one terminating NUL and stays live through lookup.
        let acl = unsafe { acl_get_link_np(name.as_ptr(), EXTENDED_ACL) };
        absent(acl)?;
    }
    Ok(())
}

pub fn reject_extended_acl(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: the caller's file descriptor remains open during lookup.
    let acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), EXTENDED_ACL) };
    absent(acl)
}

fn absent(acl: *mut c_void) -> io::Result<()> {
    if acl.is_null() {
        // Darwin reports ENOENT when the existing object has no extended ACL.
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(error);
    }
    // SAFETY: the ACL lookup returned ownership of this allocation.
    unsafe { acl_free(acl) };
    Err(unprotected())
}

fn unprotected() -> io::Error {
    io::Error::other("unprotected Mac supervision path")
}
