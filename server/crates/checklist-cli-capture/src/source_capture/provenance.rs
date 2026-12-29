use super::paths::{Leaf, Observation, refused};
use checklist_client::commands::mcp::channel::{
    WORKSPACE_ATTACHMENT_PREFIX, is_workspace_attachment,
};
use std::{
    ffi::CStr,
    fs::{File, Metadata},
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};
use uuid::Uuid;

const XATTR_NAME: &CStr = c"user.checklist.broker_attachment";

fn provenance_value(id: Uuid, meta: &Metadata) -> String {
    format!(
        "v1:{}:{}:{}:{}",
        id.hyphenated(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec()
    )
}

fn attachment_uuid(path: &str) -> Option<Uuid> {
    if !is_workspace_attachment(path) {
        return None;
    }
    Uuid::parse_str(path.strip_prefix(WORKSPACE_ATTACHMENT_PREFIX)?).ok()
}

/// Record broker provenance on an unpublished attachment file descriptor.
pub fn mark_broker_attachment(file: &File, id: Uuid) -> io::Result<()> {
    let value = provenance_value(id, &file.metadata()?);
    // SAFETY: `file` is an open descriptor, `XATTR_NAME` is NUL-terminated,
    // and `value` is valid for `value.len()` bytes during the syscall.
    let status = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            XATTR_NAME.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_xattr(file: &File, buffer: &mut [u8; 128]) -> io::Result<Option<usize>> {
    // SAFETY: `file` is open, `XATTR_NAME` is NUL-terminated, and `buffer` is writable.
    let count = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            XATTR_NAME.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if count >= 0 {
        return Ok(Some(count as usize));
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(libc::ENODATA | libc::ERANGE | libc::EOPNOTSUPP)
    ) {
        return Ok(None);
    }
    Err(error)
}

fn open_regular_leaf<'a>(
    root: &'a File,
    path: &str,
) -> io::Result<Option<(Leaf<'a>, Observation, File)>> {
    let leaf = Leaf::at(root, path)?;
    let stat = match leaf.stat() {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if stat.kind() != libc::S_IFREG || stat.links != 1 {
        return Ok(None);
    }
    let file = leaf.open_file(&stat)?;
    Ok(Some((leaf, stat, file)))
}

/// True only when `path` is a canonical root broker attachment whose file
/// carries the matching broker provenance attribute for its current content.
pub fn is_broker_attachment(root: &File, path: &str) -> io::Result<bool> {
    let Some(id) = attachment_uuid(path) else {
        return Ok(false);
    };
    let Some((leaf, stat, file)) = open_regular_leaf(root, path)? else {
        return Ok(false);
    };
    let mut buffer = [0_u8; 128];
    let Some(count) = read_xattr(&file, &mut buffer)? else {
        return Ok(false);
    };
    let meta = file.metadata()?;
    if Observation::from(&meta) != stat || leaf.stat()? != stat {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(&buffer[..count] == provenance_value(id, &meta).as_bytes())
}

/// Record every non-broker path as an untracked entry and in the exact untracked snapshot.
pub(crate) fn record_untracked(
    root: &File,
    mut out: Option<&mut std::collections::BTreeMap<String, bool>>,
    snapshot: &mut std::collections::BTreeSet<String>,
    paths: impl Iterator<Item = String>,
) -> io::Result<()> {
    for path in paths {
        if is_broker_attachment(root, &path)? {
            continue;
        }
        if let Some(map) = out.as_deref_mut() {
            map.insert(path.clone(), false);
        }
        snapshot.insert(path);
    }
    Ok(())
}
