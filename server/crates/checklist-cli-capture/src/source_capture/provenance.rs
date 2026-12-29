use super::paths::{EntryKind, Leaf, Observation, refused};
use checklist_client::commands::mcp::channel::{
    WORKSPACE_ATTACHMENT_PREFIX, is_workspace_attachment,
};
use std::{fs::File, io};
use uuid::Uuid;

#[cfg(target_os = "linux")]
const XATTR_NAME: &std::ffi::CStr = c"user.checklist.broker_attachment";

fn provenance_value(id: Uuid, obs: &Observation) -> String {
    format!(
        "v1:{}:{}:{}:{}",
        id.hyphenated(),
        obs.size,
        obs.mtime.0,
        obs.mtime.1
    )
}

fn attachment_uuid(path: &str) -> Option<Uuid> {
    if !is_workspace_attachment(path) {
        return None;
    }
    Uuid::parse_str(path.strip_prefix(WORKSPACE_ATTACHMENT_PREFIX)?).ok()
}

/// Record broker provenance on an unpublished attachment file descriptor.
#[cfg(target_os = "linux")]
pub fn mark_broker_attachment(file: &File, id: Uuid) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let value = provenance_value(id, &Observation::from_file(file)?);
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

/// Record broker provenance in an NTFS Alternate Data Stream on Windows.
#[cfg(target_os = "windows")]
pub fn mark_broker_attachment(file: &File, id: Uuid) -> io::Result<()> {
    let value = provenance_value(id, &Observation::from_file(file)?);
    checklist_client::transport::win32::fs::write_ads_preserving_mtime(
        file,
        "checklist.broker_attachment",
        value.as_bytes(),
    )
}

#[cfg(target_os = "linux")]
fn read_xattr(file: &File, buffer: &mut [u8; 128]) -> io::Result<Option<usize>> {
    use std::os::fd::AsRawFd;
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

#[cfg(target_os = "windows")]
fn read_xattr(file: &File, buffer: &mut [u8; 128]) -> io::Result<Option<usize>> {
    checklist_client::transport::win32::fs::read_ads(file, "checklist.broker_attachment", buffer)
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
    if stat.kind() != EntryKind::File || stat.links != 1 {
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
    let obs = Observation::from_file(&file)?;
    if obs != stat || leaf.stat()? != stat {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(&buffer[..count] == provenance_value(id, &obs).as_bytes())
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
