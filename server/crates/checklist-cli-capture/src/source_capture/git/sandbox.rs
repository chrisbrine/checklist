//! Landlock confinement and parent binding for each Git child.

use super::linux::{confinement, trusted};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
// Landlock ABI 1 filesystem rights, including all write and removal rights then defined.
const V1_ACCESS: u64 = (1 << 13) - 1;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
// Landlock ABI 4 network rights. They are handled with no rule, so all TCP bind and connect fail.
const NET_BIND_TCP: u64 = 1 << 0;
const NET_CONNECT_TCP: u64 = 1 << 1;
// Landlock ABI 6 scopes: no abstract UNIX socket and no signal outside the domain.
const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

#[repr(C, packed)]
struct Rule {
    access: u64,
    parent_fd: i32,
}

/// The kernel's `landlock_ruleset_attr`. ABI 3 reads only the first field,
/// ABI 4 and 5 the first two, and ABI 6 or later all three.
#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

impl RulesetAttr {
    fn for_abi(abi: i64) -> (Self, usize) {
        let net = if abi >= 4 {
            NET_BIND_TCP | NET_CONNECT_TCP
        } else {
            0
        };
        let scoped = if abi >= 6 {
            SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL
        } else {
            0
        };
        let size = match abi {
            ..=3 => size_of::<u64>(),
            4 | 5 => 2 * size_of::<u64>(),
            _ => size_of::<Self>(),
        };
        let attr = Self {
            handled_access_fs: V1_ACCESS | REFER | TRUNCATE,
            handled_access_net: net,
            scoped,
        };
        (attr, size)
    }
}

/// Query the Landlock ABI. Below 3 the sandbox cannot handle truncation, so capture refuses.
pub(super) fn abi() -> io::Result<i64> {
    // SAFETY: version query takes a null attribute and a zero size.
    let version = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) };
    if version < 0 {
        return Err(confinement("ABI probe", io::Error::last_os_error()));
    }
    if version < 3 {
        return Err(confinement(
            "ABI below 3",
            io::ErrorKind::Unsupported.into(),
        ));
    }
    Ok(version)
}

pub(super) struct Sandbox(File);

impl Sandbox {
    pub(super) fn new(root: &File, executable: &File) -> io::Result<Self> {
        let (attr, size) = RulesetAttr::for_abi(abi()?);
        // SAFETY: the attribute is a live repr(C) struct and size never exceeds it.
        let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr, size, 0) };
        if fd < 0 {
            return Err(confinement("ruleset", io::Error::last_os_error()));
        }
        // SAFETY: the kernel returned an owned ruleset descriptor.
        let sandbox = Self(unsafe { File::from_raw_fd(fd as i32) });
        sandbox.allow(root, READ_FILE | READ_DIR)?;
        sandbox.allow(executable, EXECUTE | READ_FILE)?;
        sandbox.allow_runtime()?;
        sandbox.allow_discard()?;
        Ok(sandbox)
    }

    fn allow_runtime(&self) -> io::Result<()> {
        // execve also opens Git's ELF interpreter for execution. Keep that
        // permission on trusted loader files, never on a library directory.
        let loaders: &[&str] = match std::env::consts::ARCH {
            "x86_64" => &["/lib64/ld-linux-x86-64.so.2", "/lib/ld-musl-x86_64.so.1"],
            "aarch64" => &["/lib/ld-linux-aarch64.so.1", "/lib/ld-musl-aarch64.so.1"],
            _ => &[],
        };
        let trusted_loaders = loaders
            .iter()
            .filter_map(|path| trusted(Path::new(path), 0).ok());
        for (_, loader) in trusted_loaders {
            self.allow(&loader, EXECUTE | READ_FILE)?;
        }
        for path in [
            "/usr/lib",
            "/usr/lib64",
            "/lib",
            "/lib64",
            "/etc/ld.so.cache",
        ] {
            self.allow_library(path)?;
        }
        Ok(())
    }

    fn allow_library(&self, path: &str) -> io::Result<()> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let access = if file.metadata()?.is_dir() {
            READ_FILE | READ_DIR
        } else {
            READ_FILE
        };
        self.allow(&file, access)
    }

    fn allow_discard(&self) -> io::Result<()> {
        // Git even opens the null device read/write when it already has stdio.
        // Give that permission only to the kernel's exact discard device.
        let discard = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open("/dev/null")?;
        let device = discard.metadata()?;
        if device.mode() & libc::S_IFMT != libc::S_IFCHR || device.rdev() != libc::makedev(1, 3) {
            return Err(confinement(
                "null device",
                io::ErrorKind::InvalidData.into(),
            ));
        }
        self.allow(&discard, READ_FILE | WRITE_FILE)
    }

    fn allow(&self, file: &File, access: u64) -> io::Result<()> {
        let rule = Rule {
            access,
            parent_fd: file.as_raw_fd(),
        };
        // SAFETY: the layout and descriptor ownership match LANDLOCK_RULE_PATH_BENEATH.
        let result =
            unsafe { libc::syscall(libc::SYS_landlock_add_rule, self.0.as_raw_fd(), 1, &rule, 0) };
        if result < 0 {
            return Err(confinement("rule", io::Error::last_os_error()));
        }
        Ok(())
    }

    /// Run in the forked child only: it uses no allocation.
    pub(super) fn restrict(&self) -> io::Result<()> {
        // SAFETY: both calls act on the forked child and use a live ruleset descriptor.
        let result = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                && libc::syscall(libc::SYS_landlock_restrict_self, self.0.as_raw_fd(), 0) == 0
        };
        if !result {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Run in the forked child only. The kernel kills the child when the forking
/// thread ends. A parent that ended before the call leaves another parent id.
pub(super) fn bind_to_parent(parent: libc::pid_t) -> io::Result<()> {
    // SAFETY: prctl and getppid act only on the calling process.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::getppid() != parent {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
