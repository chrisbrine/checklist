use super::{HashLimits, hash_fd};
use crate::contain::open::{Observation, open_child_nofollow, read_metadata, to_cstring};
use crate::error::ProofError;
use checklist_domain::identity::Digest;
use ring::digest::{Context, SHA256};
use std::{
    ffi::{CStr, OsString},
    fs::File,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
};

struct DirWalk {
    device: u64,
    limits: HashLimits,
    entries: usize,
    total_bytes: u64,
    context: Context,
}

pub(super) fn hash_directory(
    dir: &File,
    device: u64,
    limits: HashLimits,
) -> Result<(u64, Digest), ProofError> {
    let before = read_metadata(dir)?;
    if before.file_type() != libc::S_IFDIR || before.device != device {
        return Err(ProofError::UnsupportedKind);
    }
    let mut walk = DirWalk {
        device,
        limits,
        entries: 0,
        total_bytes: 0,
        context: Context::new(&SHA256),
    };
    walk.context.update(b"checklist-dir-v1\0");
    walk.visit(dir, "", 0)?;
    if read_metadata(dir)? != before {
        return Err(ProofError::Changed);
    }
    let digest =
        Digest::from_slice(walk.context.finish().as_ref()).map_err(|_| ProofError::Signing)?;
    Ok((walk.total_bytes, digest))
}

impl DirWalk {
    fn visit(&mut self, dir: &File, prefix: &str, depth: usize) -> Result<(), ProofError> {
        if depth > self.limits.max_dir_depth {
            return Err(ProofError::TooLarge);
        }
        let remaining = self
            .limits
            .max_dir_entries
            .checked_sub(self.entries)
            .ok_or(ProofError::TooLarge)?;
        let mut names = read_dir_names(dir, remaining)?;
        self.entries = self
            .entries
            .checked_add(names.len())
            .filter(|&count| count <= self.limits.max_dir_entries)
            .ok_or(ProofError::TooLarge)?;
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for name in names {
            self.visit_child(dir, prefix, depth, &name)?;
        }
        Ok(())
    }

    fn visit_child(
        &mut self,
        dir: &File,
        prefix: &str,
        depth: usize,
        name: &OsString,
    ) -> Result<(), ProofError> {
        let utf8 = name.to_str().ok_or(ProofError::OutsideWorkspace)?;
        if utf8.is_empty() || utf8.contains('/') || utf8.contains('\0') {
            return Err(ProofError::OutsideWorkspace);
        }
        let rel = if prefix.is_empty() {
            utf8.to_owned()
        } else {
            format!("{prefix}/{utf8}")
        };
        let cname = to_cstring(name)?;
        let info = stat_child(dir, &cname, self.device)?;
        match info.file_type() {
            libc::S_IFLNK => Err(ProofError::SymlinkEscape),
            libc::S_IFREG => self.hash_child_file(dir, &cname, &rel, &info),
            libc::S_IFDIR => self.hash_child_dir(dir, &cname, &rel, depth, &info),
            _ => Err(ProofError::UnsupportedKind),
        }
    }

    fn hash_child_file(
        &mut self,
        dir: &File,
        cname: &CStr,
        rel: &str,
        expected: &Observation,
    ) -> Result<(), ProofError> {
        if expected.links != 1 {
            return Err(ProofError::UnsupportedKind);
        }
        let remaining = self
            .limits
            .max_dir_bytes
            .checked_sub(self.total_bytes)
            .ok_or(ProofError::TooLarge)?;
        let cap = remaining.min(self.limits.max_file_bytes);
        let file = open_child_nofollow(dir, cname, libc::O_RDONLY | libc::O_NONBLOCK, self.device)?;
        let (size, digest) = hash_fd(&file, expected, cap)?;
        if stat_child(dir, cname, self.device)? != *expected {
            return Err(ProofError::Changed);
        }
        self.total_bytes = self
            .total_bytes
            .checked_add(size)
            .filter(|&total| total <= self.limits.max_dir_bytes)
            .ok_or(ProofError::TooLarge)?;
        let record = format!("f\0{rel}\0{size}\0{digest}\n");
        self.context.update(record.as_bytes());
        Ok(())
    }

    fn hash_child_dir(
        &mut self,
        dir: &File,
        cname: &CStr,
        rel: &str,
        depth: usize,
        expected: &Observation,
    ) -> Result<(), ProofError> {
        let child = open_child_nofollow(
            dir,
            cname,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
            self.device,
        )?;
        if read_metadata(&child)? != *expected {
            return Err(ProofError::Changed);
        }
        let record = format!("d\0{rel}\0\n");
        self.context.update(record.as_bytes());
        self.visit(&child, rel, depth + 1)?;
        if read_metadata(&child)? != *expected || stat_child(dir, cname, self.device)? != *expected
        {
            return Err(ProofError::Changed);
        }
        Ok(())
    }
}

fn stat_child(dir: &File, cname: &CStr, expected_dev: u64) -> Result<Observation, ProofError> {
    // SAFETY: libc::stat is POD; fstatat reads into our live stack buffer.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: dir fd and cname live through the syscall; AT_SYMLINK_NOFOLLOW never follows links.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            &raw mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(ProofError::Changed);
    }
    let obs = observation_from_stat(&st);
    if obs.device != expected_dev {
        return Err(ProofError::OutsideWorkspace);
    }
    Ok(obs)
}

fn observation_from_stat(st: &libc::stat) -> Observation {
    #[cfg(target_os = "linux")]
    let (device, size, mode, links) = (st.st_dev, st.st_size as u64, st.st_mode, st.st_nlink);
    #[cfg(target_os = "macos")]
    let (device, size, mode, links) = (
        st.st_dev as u64,
        st.st_size as u64,
        u32::from(st.st_mode),
        u64::from(st.st_nlink),
    );
    Observation {
        device,
        inode: st.st_ino,
        size,
        mode,
        links,
        mtime: (st.st_mtime, st.st_mtime_nsec),
        ctime: (st.st_ctime, st.st_ctime_nsec),
    }
}

fn read_dir_names(dir: &File, limit: usize) -> Result<Vec<OsString>, ProofError> {
    // SAFETY: dup creates an independent fd that fdopendir takes ownership of.
    let dup_fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if dup_fd < 0 {
        return Err(ProofError::Changed);
    }
    // SAFETY: dup_fd is an owned directory descriptor; fdopendir owns it on success.
    let handle = unsafe { libc::fdopendir(dup_fd) };
    if handle.is_null() {
        // SAFETY: fdopendir failed so dup_fd is still owned here.
        unsafe { libc::close(dup_fd) };
        return Err(ProofError::Changed);
    }
    let result = collect_dir_entries(handle, limit);
    // SAFETY: handle is owned and closed once.
    unsafe { libc::closedir(handle) };
    result
}

fn collect_dir_entries(handle: *mut libc::DIR, limit: usize) -> Result<Vec<OsString>, ProofError> {
    let mut names = Vec::new();
    while let Some(name) = next_dir_entry(handle)? {
        if names.len() >= limit {
            return Err(ProofError::TooLarge);
        }
        names.push(name);
    }
    Ok(names)
}

fn next_dir_entry(handle: *mut libc::DIR) -> Result<Option<OsString>, ProofError> {
    use std::os::unix::ffi::OsStringExt;
    loop {
        clear_errno();
        // SAFETY: handle is an open DIR* owned by the caller.
        let entry = unsafe { libc::readdir(handle) };
        if entry.is_null() {
            return (last_errno() == 0)
                .then_some(None)
                .ok_or(ProofError::Changed);
        }
        // SAFETY: entry is non-null and d_name is NUL-terminated.
        let bytes = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if bytes != b"." && bytes != b".." {
            return Ok(Some(OsString::from_vec(bytes.to_vec())));
        }
    }
}

fn clear_errno() {
    #[cfg(target_os = "linux")]
    // SAFETY: thread-local errno pointer is valid on Linux.
    unsafe {
        *libc::__errno_location() = 0;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: thread-local errno pointer is valid on macOS.
    unsafe {
        *libc::__error() = 0;
    }
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
