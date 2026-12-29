use std::{
    ffi::{CStr, OsStr},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

/// Kernel process identity used by both desktop transports. A PID can be reused.
pub fn process_start(pid: u32) -> Option<(u32, u64)> {
    let info = process_record(pid)?;
    if info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000 {
        return None;
    }
    let micros = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)?;
    Some((info.pbi_uid, micros))
}

/// Read the complete live BSD process record for this exact PID.
pub fn process_record(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 1)?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the kernel receives a writable buffer of the requested size.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return None;
    }
    // SAFETY: proc_pidinfo returned the full BSD info record.
    let info = unsafe { info.assume_init() };
    (info.pbi_pid == pid as u32).then_some(info)
}

pub fn home_directory() -> Option<PathBuf> {
    // SAFETY: getuid has no arguments.
    account_home(unsafe { libc::getuid() })
}

pub fn account_home(uid: u32) -> Option<PathBuf> {
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    let mut buffer = [0_u8; 16 * 1024];
    // SAFETY: The passwd call borrows writable storage for the result and any
    // backing strings for the duration of the call.
    if unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    } != 0
        || found.is_null()
    {
        return None;
    }
    // SAFETY: a successful lookup returned a populated record in pwd.
    let home = unsafe { pwd.assume_init().pw_dir };
    if home.is_null() {
        return None;
    }
    // SAFETY: pw_dir points to a NUL-terminated string in the returned buffer.
    let path = PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(home) }.to_bytes(),
    ));
    path.is_absolute().then_some(path)
}

pub fn gone(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 queries existence without sending a signal.
    (unsafe { libc::kill(pid, 0) }) == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

pub fn executable(pid: u32) -> Option<PathBuf> {
    let mut bytes = [0_u8; 4096];
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: proc_pidpath receives a valid buffer with the exact maximum length.
    let len = unsafe { libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if len <= 0 {
        return None;
    }
    let path = CStr::from_bytes_until_nul(&bytes).ok()?;
    Some(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
}
