//! Linux fast-path `/proc/<pid>/task/<tid>/fd` scanner using `fdopendir` + stack `readlinkat`.

use super::{Clock, DescriptorRead, OutOfTime, Stat, check_long_non_ipc, is_esrch, vanished};
use std::{
    ffi::{CStr, OsStr},
    fs, io,
    os::{
        fd::{FromRawFd, IntoRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Instant,
};

struct DirStream(*mut libc::DIR);

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `fdopendir` and has not been closed yet.
        unsafe { libc::closedir(self.0) };
    }
}

fn open_fd_dir(fd_dir: &Path) -> io::Result<Option<DirStream>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(fd_dir)
    {
        Ok(file) => file,
        Err(error) if vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let raw = file.into_raw_fd();
    // SAFETY: `raw` is an open directory fd; `fdopendir` owns it on non-null return.
    let dir = unsafe { libc::fdopendir(raw) };
    if dir.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed so we still own `raw`.
        drop(unsafe { OwnedFd::from_raw_fd(raw) });
        return if vanished(&error) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(DirStream(dir)))
}

pub(super) fn scan_thread_table(
    proc: &Path,
    thread_dir: &Path,
    links: &[&str],
    held: &mut [bool],
    (deadline, clock, stat): (Instant, Clock<'_>, Stat),
) -> io::Result<bool> {
    let fd_dir = thread_dir.join("fd");
    let Some(dir) = open_fd_dir(&fd_dir)? else {
        return Ok(false);
    };
    // SAFETY: `dir.0` is an open `DIR*`.
    let dir_fd = unsafe { libc::dirfd(dir.0) };
    let max_link = links.iter().map(|l| l.len()).max().unwrap_or(0);
    let mut buf = [0_u8; 256];
    loop {
        let name_ptr = match next_dirent(dir.0)? {
            Dirent::Entry(ptr) => ptr,
            Dirent::Eof => return Ok(true),
            Dirent::Vanished => return Ok(false),
        };
        if is_dot_entry(name_ptr) {
            continue;
        }
        if clock() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, OutOfTime));
        }
        if !read_stack_target(
            (proc, &fd_dir, dir_fd),
            (name_ptr, &mut buf, max_link),
            (links, held),
            stat,
        )? {
            return Ok(false);
        }
    }
}

enum Dirent {
    Entry(*const libc::c_char),
    Eof,
    Vanished,
}

fn next_dirent(dir: *mut libc::DIR) -> io::Result<Dirent> {
    // SAFETY: `dir` is valid; reset errno before `readdir` to distinguish EOF from errors.
    unsafe {
        *libc::__errno_location() = 0;
        let entry = libc::readdir(dir);
        if !entry.is_null() {
            return Ok(Dirent::Entry((*entry).d_name.as_ptr()));
        }
        let code = *libc::__errno_location();
        if code == 0 {
            return Ok(Dirent::Eof);
        }
        let err = io::Error::from_raw_os_error(code);
        if vanished(&err) {
            Ok(Dirent::Vanished)
        } else {
            Err(err)
        }
    }
}

fn is_dot_entry(name: *const libc::c_char) -> bool {
    // SAFETY: `name` points to a NUL-terminated `d_name` from `readdir`.
    unsafe {
        let b0 = *name as u8;
        b0 == b'.' && (*name.add(1) == 0 || (*name.add(1) as u8 == b'.' && *name.add(2) == 0))
    }
}

fn read_stack_target(
    (proc, fd_dir, dir_fd): (&Path, &Path, libc::c_int),
    (name_ptr, buf, max_link): (*const libc::c_char, &mut [u8; 256], usize),
    (links, held): (&[&str], &mut [bool]),
    stat: Stat,
) -> io::Result<bool> {
    // SAFETY: `dir_fd`, `name_ptr`, and `buf` are valid for `readlinkat`.
    let n = unsafe { libc::readlinkat(dir_fd, name_ptr, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        let error = io::Error::last_os_error();
        let path = entry_path(fd_dir, name_ptr);
        return handle_readlink_error((proc, &path), error, links, stat);
    }
    let n = n as usize;
    if n < buf.len() {
        record_bytes(&buf[..n], links, held);
    } else if max_link >= buf.len() {
        let path = entry_path(fd_dir, name_ptr);
        match fs::read_link(&path) {
            Ok(target) => record_bytes(target.as_os_str().as_encoded_bytes(), links, held),
            Err(error) => return handle_readlink_error((proc, &path), error, links, stat),
        }
    }
    Ok(true)
}

fn handle_readlink_error(
    (proc, path): (&Path, &Path),
    error: io::Error,
    links: &[&str],
    stat: Stat,
) -> io::Result<bool> {
    if is_esrch(&error) {
        return Ok(false);
    }
    if error.kind() == io::ErrorKind::NotFound {
        return Ok(true);
    }
    match check_long_non_ipc((proc, path), &error, links, stat) {
        Some(DescriptorRead::Skip) => Ok(true),
        None => Err(error),
    }
}

fn entry_path(fd_dir: &Path, name_ptr: *const libc::c_char) -> PathBuf {
    // SAFETY: `name_ptr` is a NUL-terminated `d_name` from `readdir`.
    let bytes = unsafe { CStr::from_ptr(name_ptr).to_bytes() };
    fd_dir.join(OsStr::from_bytes(bytes))
}

fn record_bytes(target: &[u8], links: &[&str], held: &mut [bool]) {
    for (slot, link) in held.iter_mut().zip(links) {
        *slot |= target == link.as_bytes();
    }
}
