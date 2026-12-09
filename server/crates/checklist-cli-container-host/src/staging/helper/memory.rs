use std::{io, ptr};

/// Git inherits this ceiling. Capture streams file bytes, so its heap holds
/// path and index data for up to 50,000 entries, plus bounded Git output.
pub(super) const ADDRESS_SPACE: u64 = 2 * 1024 * 1024 * 1024;

pub(super) fn limit() -> io::Result<()> {
    let mut limits = libc::rlimit64 {
        rlim_cur: 0,
        rlim_max: 0,
    };
    prlimit(ptr::null(), &mut limits)?;
    limits.rlim_cur = limits.rlim_cur.min(ADDRESS_SPACE);
    limits.rlim_max = limits.rlim_max.min(ADDRESS_SPACE);
    prlimit(&limits, ptr::null_mut())
}

fn prlimit(next: *const libc::rlimit64, old: *mut libc::rlimit64) -> io::Result<()> {
    // SAFETY: these pointers each name a live limit or are null. PID 0 is this child.
    let result = unsafe { libc::syscall(libc::SYS_prlimit64, 0, libc::RLIMIT_AS, next, old) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
