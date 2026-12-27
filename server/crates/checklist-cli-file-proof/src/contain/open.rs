use crate::error::ProofError;
use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

#[cfg(target_os = "linux")]
pub(super) const SEARCH_DIR: i32 = libc::O_PATH | libc::O_DIRECTORY;
#[cfg(target_os = "macos")]
pub(super) const SEARCH_DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) links: u64,
    pub(super) mtime: (i64, i64),
    pub(super) ctime: (i64, i64),
}

impl Observation {
    pub(super) fn file_type(&self) -> libc::mode_t {
        #[cfg(target_os = "macos")]
        let mask = u32::from(libc::S_IFMT);
        #[cfg(target_os = "linux")]
        let mask = libc::S_IFMT;
        (self.mode & mask) as libc::mode_t
    }
}

pub(super) fn read_metadata(file: &File) -> Result<Observation, ProofError> {
    let meta = file.metadata().map_err(|_| ProofError::Changed)?;
    Ok(Observation {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.len(),
        mode: meta.mode(),
        links: meta.nlink(),
        mtime: (meta.mtime(), meta.mtime_nsec()),
        ctime: (meta.ctime(), meta.ctime_nsec()),
    })
}

pub(super) fn to_cstring(value: &OsStr) -> Result<CString, ProofError> {
    CString::new(value.as_bytes()).map_err(|_| ProofError::OutsideWorkspace)
}

pub(super) fn open_canonical_root(path: &Path) -> Result<File, ProofError> {
    if !path.is_absolute() || path.parent().is_none() {
        return Err(ProofError::RootMismatch);
    }
    let resolved = fs::canonicalize(path).map_err(|_| ProofError::RootMismatch)?;
    if resolved.as_os_str() != path.as_os_str() {
        return Err(ProofError::RootMismatch);
    }
    let mut cursor = File::open("/").map_err(|_| ProofError::RootMismatch)?;
    for segment in path.components() {
        if let Component::Normal(name) = segment {
            let leaf = to_cstring(name).map_err(|_| ProofError::RootMismatch)?;
            cursor = open_at(&cursor, &leaf, SEARCH_DIR | libc::O_NOFOLLOW)
                .map_err(|err| map_root_error(&err))?;
        }
    }
    Ok(cursor)
}

pub(super) fn open_at(dir: &File, leaf: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: owned directory descriptor and NUL-terminated leaf live through the syscall.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), leaf.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a newly owned file descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct LinuxOpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

#[cfg(target_os = "linux")]
pub(super) fn open_beneath(root: &File, rel: &CStr, flags: i32) -> Result<File, ProofError> {
    validate_rel_cstr(rel)?;
    // RESOLVE_NO_XDEV (1) | RESOLVE_NO_MAGICLINKS (2) | RESOLVE_NO_SYMLINKS (4) | RESOLVE_BENEATH (8)
    let how = LinuxOpenHow {
        flags: (flags | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: 0x01 | 0x02 | 0x04 | 0x08,
    };
    // SAFETY: LinuxOpenHow matches kernel struct open_how; root and rel stay alive for the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            rel.as_ptr(),
            (&raw const how).cast::<libc::c_void>(),
            size_of::<LinuxOpenHow>(),
        )
    };
    if fd < 0 {
        return Err(map_open_error(&io::Error::last_os_error()));
    }
    // SAFETY: openat2 returned a newly owned file descriptor.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

#[cfg(target_os = "macos")]
pub(super) fn open_beneath(root: &File, rel: &CStr, flags: i32) -> Result<File, ProofError> {
    validate_rel_cstr(rel)?;
    let device = root.metadata().map_err(|_| ProofError::RootMismatch)?.dev();
    let mut parent = root.try_clone().map_err(|_| ProofError::RootMismatch)?;
    let mut parts = rel.to_bytes().split(|&byte| byte == b'/').peekable();
    while let Some(part) = parts.next() {
        let segment = to_cstring(OsStr::from_bytes(part))?;
        if parts.peek().is_none() {
            return mac_open_step(&parent, &segment, flags, device);
        }
        parent = mac_open_step(&parent, &segment, SEARCH_DIR, device)?;
    }
    Err(ProofError::OutsideWorkspace)
}

fn validate_rel_cstr(rel: &CStr) -> Result<(), ProofError> {
    let bytes = rel.to_bytes();
    if bytes.is_empty() {
        return Err(ProofError::OutsideWorkspace);
    }
    for part in bytes.split(|&byte| byte == b'/') {
        if part.is_empty() || part == b"." || part == b".." {
            return Err(ProofError::OutsideWorkspace);
        }
    }
    Ok(())
}

pub(super) fn parse_raw_segments(rest: &[u8]) -> Result<Vec<&str>, ProofError> {
    if rest.is_empty() {
        return Err(ProofError::OutsideWorkspace);
    }
    let mut parts = Vec::new();
    for seg in rest.split(|&byte| byte == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(ProofError::OutsideWorkspace);
        }
        let text = std::str::from_utf8(seg).map_err(|_| ProofError::OutsideWorkspace)?;
        parts.push(text);
    }
    Ok(parts)
}

pub(super) fn open_self_dir(root: &File, expected_pin: (u64, u64)) -> Result<File, ProofError> {
    let dir = open_at(
        root,
        c".",
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
    )
    .map_err(|err| map_open_error(&err))?;
    let info = read_metadata(&dir)?;
    if (info.device, info.inode) != expected_pin || info.file_type() != libc::S_IFDIR {
        return Err(ProofError::RootMismatch);
    }
    Ok(dir)
}

#[cfg(target_os = "macos")]
fn mac_open_step(dir: &File, rel: &CStr, flags: i32, device: u64) -> Result<File, ProofError> {
    let file =
        open_at(dir, rel, flags | libc::O_NOFOLLOW_ANY).map_err(|err| map_open_error(&err))?;
    let meta = file.metadata().map_err(|_| ProofError::Changed)?;
    if meta.dev() != device {
        return Err(ProofError::OutsideWorkspace);
    }
    Ok(file)
}

pub(super) fn pin_leaf(root: &File, rel: &CStr) -> Result<File, ProofError> {
    #[cfg(target_os = "linux")]
    let flags = libc::O_PATH | libc::O_NOFOLLOW;
    #[cfg(target_os = "macos")]
    let flags = libc::O_EVTONLY | libc::O_NONBLOCK;
    open_beneath(root, rel, flags)
}

pub(super) fn map_open_error(error: &io::Error) -> ProofError {
    match error.raw_os_error() {
        Some(libc::ELOOP) => ProofError::SymlinkEscape,
        Some(libc::EXDEV) => ProofError::OutsideWorkspace,
        Some(libc::ENOENT | libc::ENOTDIR) => ProofError::Missing,
        Some(libc::EAGAIN) => ProofError::Changed,
        _ => ProofError::OutsideWorkspace,
    }
}

fn map_root_error(error: &io::Error) -> ProofError {
    match error.raw_os_error() {
        Some(libc::ELOOP) => ProofError::SymlinkEscape,
        _ => ProofError::RootMismatch,
    }
}

pub(super) fn open_child_nofollow(
    dir: &File,
    name: &CStr,
    flags: i32,
    expected_dev: u64,
) -> Result<File, ProofError> {
    let bytes = name.to_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(ProofError::OutsideWorkspace);
    }
    let file = open_beneath(dir, name, flags)?;
    let meta = read_metadata(&file)?;
    if meta.device != expected_dev {
        return Err(ProofError::OutsideWorkspace);
    }
    Ok(file)
}
