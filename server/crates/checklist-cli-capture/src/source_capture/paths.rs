use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path},
};

pub(super) fn refused(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn relative(path: &str) -> io::Result<()> {
    if path.is_empty()
        || path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}

fn name(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    if !path.is_absolute() || path.as_os_str() != fs::canonicalize(path)?.as_os_str() {
        return Err(refused("ROOT_MISMATCH"));
    }
    let mut dir = File::open("/")?;
    for part in path.components() {
        if let Component::Normal(part) = part {
            dir = open_at(&dir, &name(part)?, libc::O_RDONLY | libc::O_DIRECTORY)?;
        }
    }
    Ok(dir)
}

fn open_at(dir: &File, leaf: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: the owned directory descriptor and NUL-terminated name live through the call.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            leaf.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

// Resolve the whole relative path from the pinned root in one lookup. NO_XDEV
// rejects bind mounts even when their device matches the root.
fn open_beneath(root: &File, path: &CStr, flags: i32) -> io::Result<File> {
    const RESOLVE_NO_XDEV: u64 = 1;
    const RESOLVE_NO_SYMLINKS: u64 = 4;
    const RESOLVE_BENEATH: u64 = 8;
    let options = [
        (flags | libc::O_CLOEXEC) as u64,
        0,
        RESOLVE_BENEATH | RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS,
    ];
    // SAFETY: the Linux open_how ABI is three u64s. The root and path are live.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            options.as_ptr(),
            size_of_val(&options),
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::ELOOP | libc::EXDEV) => refused("SOURCE_PATH_OUTSIDE_SCOPE"),
            Some(libc::EAGAIN) => refused("SOURCE_CHANGED"),
            Some(libc::ENOSYS) => refused("SOURCE_GIT_CONFINEMENT_UNAVAILABLE"),
            _ => error,
        });
    }
    // SAFETY: openat2 returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

pub(super) struct Leaf<'a> {
    root: &'a File,
    path: CString,
}

impl<'a> Leaf<'a> {
    pub(super) fn at(root: &'a File, path: &str) -> io::Result<Self> {
        Ok(Self {
            root,
            path: name(OsStr::new(path))?,
        })
    }

    fn pin(&self) -> io::Result<File> {
        open_beneath(self.root, &self.path, libc::O_PATH | libc::O_NOFOLLOW)
    }

    pub(super) fn stat(&self) -> io::Result<Observation> {
        Ok(Observation::from(&self.pin()?.metadata()?))
    }

    pub(super) fn open_file(&self, expected: &Observation) -> io::Result<File> {
        let file = open_beneath(self.root, &self.path, libc::O_RDONLY | libc::O_NONBLOCK)?;
        if Observation::from(&file.metadata()?) != *expected || expected.links != 1 {
            return Err(refused("SOURCE_CHANGED"));
        }
        Ok(file)
    }

    pub(super) fn read_link(&self, expected: &Observation) -> io::Result<String> {
        let leaf = self.pin()?;
        if Observation::from(&leaf.metadata()?) != *expected {
            return Err(refused("SOURCE_CHANGED"));
        }
        let mut bytes = [0_u8; 1025];
        // SAFETY: an empty name reads the symlink opened with O_PATH | O_NOFOLLOW.
        // The owned descriptor is live and the buffer is writable for its length.
        let count = unsafe {
            libc::readlinkat(
                leaf.as_raw_fd(),
                c"".as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if count as usize >= bytes.len() {
            return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        std::str::from_utf8(&bytes[..count as usize])
            .map(str::to_owned)
            .map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Observation {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) links: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Observation {
    pub(super) fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT
    }
}

impl From<&Metadata> for Observation {
    fn from(meta: &Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            mode: meta.mode(),
            links: meta.nlink(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

pub(super) fn trusted_node(path: &Path, owner: u32, flags: i32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.uid() != 0 && meta.uid() != owner || meta.mode() & 0o022 != 0 {
        return Err(refused("SOURCE_GIT_UNTRUSTED"));
    }
    Ok(file)
}
