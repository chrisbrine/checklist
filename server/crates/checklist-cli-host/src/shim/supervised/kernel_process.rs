use super::SignedProcess;
use std::{io, os::unix::ffi::OsStringExt, path::PathBuf};

// Darwin sys/sysctl.h struct kinfo_proc layout, identical on arm64 and x86_64.
// PROC_PIDTBSDINFO needs the same user or root, so a user shim cannot read the
// root supervisor with it. KERN_PROC_PID reads the same kernel fields for any user.
const KINFO_SIZE: usize = 648;
const START_SECONDS: usize = 0;
const START_MICROSECONDS: usize = 8;
const PID: usize = 40;
const EFFECTIVE_UID: usize = 420;
const EFFECTIVE_GID: usize = 428;

/// Read one process generation from the kernel: its PID, start time,
/// effective user and group, and executable path.
pub(super) fn process(pid: i32) -> io::Result<SignedProcess> {
    let refused =
        |step: &str| io::Error::other(format!("Checklist process identity unavailable: {step}"));
    if pid <= 1 {
        return Err(refused("invalid process ID"));
    }
    let record = kinfo(pid).map_err(|error| refused(&format!("process record ({error})")))?;
    let executable = executable(pid).ok_or_else(|| refused("executable path"))?;
    let started = (
        read::<i64>(&record, START_SECONDS) as u64,
        u64::from(read::<i32>(&record, START_MICROSECONDS) as u32),
    );
    if read::<i32>(&record, PID) != pid || started.0 == 0 {
        return Err(refused("process record mismatch"));
    }
    Ok(SignedProcess {
        pid,
        started,
        uid: read::<u32>(&record, EFFECTIVE_UID),
        gid: read::<u32>(&record, EFFECTIVE_GID),
        executable,
        code_hash: [0; 20],
    })
}

fn kinfo(pid: i32) -> io::Result<[u8; KINFO_SIZE]> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut record = [0_u8; KINFO_SIZE];
    let mut length = KINFO_SIZE;
    // SAFETY: mib and record are writable buffers of the stated sizes.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            record.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length != KINFO_SIZE {
        return Err(io::Error::other("no such process"));
    }
    Ok(record)
}

fn executable(pid: i32) -> Option<PathBuf> {
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: path is a writable buffer of the supplied size.
    let bytes = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let end = path.iter().position(|byte| *byte == 0)?;
    (bytes > 0 && end > 0)
        .then(|| PathBuf::from(std::ffi::OsString::from_vec(path[..end].to_vec())))
}

fn read<T: Copy>(record: &[u8; KINFO_SIZE], offset: usize) -> T {
    assert!(offset + size_of::<T>() <= KINFO_SIZE);
    // SAFETY: the assertion keeps the unaligned read inside the record.
    unsafe { record.as_ptr().add(offset).cast::<T>().read_unaligned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bsd_info(pid: i32) -> libc::proc_bsdinfo {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: info is a writable proc_bsdinfo buffer.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        assert_eq!(read, size);
        // SAFETY: proc_pidinfo initialized the complete record.
        unsafe { info.assume_init() }
    }

    #[test]
    fn mac_process_identity_matches_the_bsd_record_for_the_same_user() {
        let pid = std::process::id() as i32;
        let info = bsd_info(pid);
        let process = process(pid).unwrap();
        assert_eq!(
            process.started,
            (info.pbi_start_tvsec, info.pbi_start_tvusec)
        );
        assert_eq!((process.uid, process.gid), (info.pbi_uid, info.pbi_gid));
        assert_eq!(
            process.executable.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
    }

    #[test]
    fn mac_process_identity_reads_a_root_process_from_any_user() {
        // launchd is root. A user shim must read its root supervisor the same way.
        let record = kinfo(1).unwrap();
        assert_eq!(read::<i32>(&record, PID), 1);
        assert_eq!(
            (
                read::<u32>(&record, EFFECTIVE_UID),
                read::<u32>(&record, EFFECTIVE_GID)
            ),
            (0, 0)
        );
        assert_ne!(read::<i64>(&record, START_SECONDS), 0);
        assert!(process(1).is_err());
        assert!(kinfo(i32::MAX).is_err());
    }
}
