use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

#[cfg(target_os = "linux")]
const SEARCH_DIRECTORY: i32 = libc::O_PATH | libc::O_DIRECTORY;
#[cfg(target_os = "macos")]
const SEARCH_DIRECTORY: i32 = libc::O_SEARCH;

pub(super) fn refused(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn relative(path: &str) -> io::Result<()> {
    if !checklist_client::transport::valid_source_path(path) {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}

fn name(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    open_directory(path, SEARCH_DIRECTORY)
}

#[cfg(target_os = "linux")]
pub(super) fn open_git_root(path: &Path) -> io::Result<File> {
    // Retain the readable directory descriptor used by the Linux Git sandbox.
    open_directory(path, libc::O_RDONLY | libc::O_DIRECTORY)
}

fn open_directory(path: &Path, access: i32) -> io::Result<File> {
    if !path.is_absolute() || path.as_os_str() != fs::canonicalize(path)?.as_os_str() {
        return Err(refused("ROOT_MISMATCH"));
    }
    let mut dir = File::open("/")?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        if let Component::Normal(part) = part {
            let flags = if parts.peek().is_some() {
                SEARCH_DIRECTORY
            } else {
                access
            };
            dir = open_at(&dir, &name(part)?, flags | libc::O_NOFOLLOW)?;
        }
    }
    Ok(dir)
}

fn open_at(dir: &File, leaf: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: the owned directory descriptor and NUL-terminated name live through the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), leaf.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

// Resolve the whole relative path from the pinned root in one lookup. NO_XDEV
// rejects bind mounts even when their device matches the root.
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "macos")]
fn open_beneath(root: &File, path: &CStr, flags: i32) -> io::Result<File> {
    // Check each ancestor for a mounted volume. Open the whole selector from
    // the pinned root with the kernel's all-component no-follow flag.
    let device = root.metadata()?.dev();
    let mut parent = root.try_clone()?;
    let mut parts = path.to_bytes().split(|&byte| byte == b'/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        parent = mac_open_at(
            &parent,
            &name(OsStr::from_bytes(part))?,
            SEARCH_DIRECTORY,
            device,
        )?;
    }
    mac_open_at(root, path, flags, device)
}

#[cfg(target_os = "macos")]
fn mac_open_at(dir: &File, path: &CStr, flags: i32, device: u64) -> io::Result<File> {
    let file = open_at(dir, path, flags | libc::O_NOFOLLOW_ANY).map_err(|error| {
        if error.raw_os_error() == Some(libc::ELOOP) {
            refused("SOURCE_PATH_OUTSIDE_SCOPE")
        } else {
            error
        }
    })?;
    if file.metadata()?.dev() != device {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(file)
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
        #[cfg(target_os = "linux")]
        let flags = libc::O_PATH | libc::O_NOFOLLOW;
        #[cfg(target_os = "macos")]
        let flags = libc::O_EVTONLY | libc::O_NONBLOCK;
        open_beneath(self.root, &self.path, flags)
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

    #[cfg(target_os = "linux")]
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
    pub(super) fn kind(&self) -> libc::mode_t {
        #[cfg(target_os = "linux")]
        let mode = self.mode;
        #[cfg(target_os = "macos")]
        let mode = self.mode as libc::mode_t;
        mode & libc::S_IFMT
    }

    #[cfg(target_os = "linux")]
    pub(super) fn is_racy(
        &self,
        pass_start: std::time::SystemTime,
        verify_now: std::time::SystemTime,
    ) -> bool {
        let Some(start) = unix_nanos(pass_start) else {
            return true;
        };
        let Some(now) = unix_nanos(verify_now) else {
            return true;
        };
        if now < start {
            return true;
        }
        // Filesystem coarse timer ticks can share a timestamp with writes right
        // before capture began; re-hash any entry touched within 1s of start or in the future.
        let cutoff = start.saturating_sub(1_000_000_000);
        let mtime = timestamp_nanos(self.mtime);
        let ctime = timestamp_nanos(self.ctime);
        mtime >= cutoff || ctime >= cutoff || mtime > now || ctime > now
    }
}

#[cfg(target_os = "linux")]
fn unix_nanos(time: std::time::SystemTime) -> Option<i128> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos() as i128)
}

#[cfg(target_os = "linux")]
fn timestamp_nanos((secs, nanos): (i64, i64)) -> i128 {
    i128::from(secs)
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(nanos))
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

#[cfg(target_os = "linux")]
pub(super) fn trusted_node(path: &Path, owner: u32, flags: i32) -> io::Result<File> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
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

pub(super) fn copy_file(
    root: &File,
    path: &str,
    destination: &mut File,
    limit: u64,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    use io::{Read as _, Write as _};
    use ring::digest;
    let leaf = Leaf::at(root, path)?;
    let expected = leaf.stat()?;
    if expected.kind() != libc::S_IFREG || expected.links != 1 {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    if expected.size > limit {
        return Err(refused("FILE_TOO_LARGE"));
    }
    let mut source = leaf.open_file(&expected)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut size = 0;
    loop {
        live()?;
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > expected.size {
            return Err(refused("SOURCE_CHANGED"));
        }
        hash.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
    }
    if size != expected.size
        || leaf.stat()? != expected
        || Observation::from(&source.metadata()?) != expected
    {
        return Err(refused("SOURCE_CHANGED"));
    }
    let checksum = hash
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((size, checksum))
}
