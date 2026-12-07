use std::{
    ffi::{CStr, OsStr},
    io,
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::PathBuf,
    ptr,
};
use tokio::net::UnixStream;

// XNU proc_info_private.h exposes the BSD snapshot and generation in one read.
const PROC_PIDT_BSDINFOWITHUNIQID: i32 = 18;

#[repr(C)]
struct ProcessInfo {
    bsd: libc::proc_bsdinfo,
    image_uuid: [u8; 16],
    unique_id: u64,
    parent_unique_id: u64,
    version: i32,
    parent_version: i32,
    reserved: [u64; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub uid: u32,
    pub gid: u32,
    pub started: (u64, u64),
    pub unique_id: u64,
    parent_unique_id: u64,
    parent_version: u32,
    pub version: u32,
}

impl Process {
    pub fn read(pid: u32) -> Option<Self> {
        if pid <= 1 {
            return None;
        }
        let info: ProcessInfo = proc_info(pid, PROC_PIDT_BSDINFOWITHUNIQID)?;
        let bsd = info.bsd;
        (bsd.pbi_pid == pid
            && bsd.pbi_status != libc::SZOMB
            && bsd.pbi_start_tvsec != 0
            && bsd.pbi_start_tvusec < 1_000_000
            && info.unique_id != 0)
            .then_some(Self {
                pid,
                parent: bsd.pbi_ppid,
                uid: bsd.pbi_uid,
                gid: bsd.pbi_gid,
                started: (bsd.pbi_start_tvsec, bsd.pbi_start_tvusec),
                unique_id: info.unique_id,
                parent_unique_id: info.parent_unique_id,
                parent_version: info.parent_version as u32,
                // XNU exports the same bit pattern in the token and proc record.
                version: info.version as u32,
            })
    }

    pub fn is_child_of(self, parent: Self) -> bool {
        self.parent == parent.pid
            && self.parent_unique_id == parent.unique_id
            && self.parent_version == parent.version
            && (self.uid, self.gid) == (parent.uid, parent.gid)
            && parent.started <= self.started
    }

    #[cfg(test)]
    pub(super) fn fixture(pid: u32, parent: u32, started: (u64, u64)) -> Self {
        Self {
            pid,
            parent,
            started,
            uid: 501,
            gid: 20,
            unique_id: u64::from(pid),
            parent_unique_id: u64::from(parent),
            parent_version: parent + 1000,
            version: pid + 1000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

pub fn workspace(pid: u32) -> Option<Workspace> {
    let record: libc::proc_vnodepathinfo = proc_info(pid, libc::PROC_PIDVNODEPATHINFO)?;
    let cwd = record.pvi_cdir;
    // SAFETY: vip_path is an initialized fixed array of char from the kernel.
    let bytes = unsafe {
        std::slice::from_raw_parts(cwd.vip_path.as_ptr().cast(), size_of_val(&cwd.vip_path))
    };
    let path = PathBuf::from(OsStr::from_bytes(
        CStr::from_bytes_until_nul(bytes).ok()?.to_bytes(),
    ));
    let stat = cwd.vip_vi.vi_stat;
    (path.has_root() && path.parent().is_some() && stat.vst_ino != 0).then_some(Workspace {
        path,
        device: device_number(stat.vst_dev),
        inode: stat.vst_ino,
    })
}

fn device_number(device: u32) -> u64 {
    // Match MetadataExt::dev, which sign-extends Darwin dev_t.
    (device as libc::dev_t) as u64
}

fn proc_info<T>(pid: u32, flavor: i32) -> Option<T> {
    let mut info = MaybeUninit::<T>::uninit();
    let size = i32::try_from(size_of::<T>()).ok()?;
    // SAFETY: each caller selects its exact proc_info structure and size.
    if unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            flavor,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return None;
    }
    // SAFETY: Darwin returned the complete record.
    Some(unsafe { info.assume_init() })
}

/// Read and verify the kernel audit token against the peer's current process.
pub fn audited_peer(
    stream: &UnixStream,
    pid: i32,
    credentials: (u32, u32),
    started: (u64, u64),
) -> io::Result<[u32; 8]> {
    let mut token = [0_u32; 8];
    let mut size = size_of_val(&token) as libc::socklen_t;
    // SAFETY: the socket is borrowed and both output buffers have their declared size.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let current = u32::try_from(pid).ok().and_then(Process::read);
    if result == 0
        && size as usize == size_of_val(&token)
        && current.is_some_and(|current| matches_peer(&token, (pid, credentials, started), current))
    {
        return Ok(token);
    }
    Err(io::Error::other(
        "Mac shim audit token does not match its live process",
    ))
}

pub fn matches_peer(
    token: &[u32; 8],
    (pid, credentials, started): (i32, (u32, u32), (u64, u64)),
    live: Process,
) -> bool {
    // Darwin audit_token_to_au32: effective UID/GID, PID and PID version.
    (token[1], token[2], token[5], token[7]) == (live.uid, live.gid, live.pid, live.version)
        && (credentials, pid as u32, started) == ((live.uid, live.gid), live.pid, live.started)
}

#[cfg(test)]
mod tests;

pub fn account_home(uid: u32) -> Option<PathBuf> {
    let mut record = MaybeUninit::<libc::passwd>::uninit();
    let mut result = ptr::null_mut();
    let mut storage = [0_u8; 16 * 1024];
    // SAFETY: all outputs and the backing storage are writable for the call.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            record.as_mut_ptr(),
            storage.as_mut_ptr().cast(),
            storage.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    // SAFETY: the result points to a complete record and its path lives in storage.
    let home = unsafe { record.assume_init().pw_dir };
    if home.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r returns a NUL-terminated home.
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(
        unsafe { CStr::from_ptr(home) }.to_bytes(),
    ));
    path.is_absolute().then_some(path)
}
