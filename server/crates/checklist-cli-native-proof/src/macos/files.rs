use std::{
    ffi::{CStr, OsStr},
    mem::{MaybeUninit, size_of},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
};
const MAX_DESCRIPTORS: usize = 32_768;

#[repr(C)]
struct VnodeFile {
    // Darwin struct proc_fileinfo. Its largest field is off_t at offset 8.
    flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guardflags: u32,
    vnode: libc::vnode_info_path,
}

/// Visit the live vnode records. An incomplete snapshot cannot establish absence.
pub fn visit(pid: u32, mut matched: impl FnMut(&Path, u32, u64) -> bool) -> Option<bool> {
    let pid = i32::try_from(pid).ok()?;
    for file in descriptors(pid)? {
        // SAFETY: the kernel initialized exactly written whole records.
        let file = unsafe { file.assume_init() };
        if file.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let mut vnode = MaybeUninit::<VnodeFile>::uninit();
        let size = i32::try_from(size_of::<VnodeFile>()).ok()?;
        // SAFETY: the locally mirrored Darwin struct matches the SDK field layout.
        // PROC_PIDFDVNODEPATHINFO is 2 in sys/proc_info.h.
        let written =
            unsafe { libc::proc_pidfdinfo(pid, file.proc_fd, 2, vnode.as_mut_ptr().cast(), size) };
        if written != size {
            return None;
        }
        // SAFETY: the complete vnode record was initialized above. Darwin's
        // c_char array has one byte per element and includes the full path.
        let vnode = unsafe { vnode.assume_init() }.vnode;
        let stat = vnode.vip_vi.vi_stat;
        let path = vnode.vip_path.as_flattened();
        let path = unsafe { std::slice::from_raw_parts(path.as_ptr().cast::<u8>(), path.len()) };
        let name = CStr::from_bytes_until_nul(path).ok()?;
        if matched(
            Path::new(OsStr::from_bytes(name.to_bytes())),
            stat.vst_dev,
            stat.vst_ino,
        ) {
            return Some(true);
        }
    }
    Some(false)
}

fn descriptors(pid: i32) -> Option<Vec<MaybeUninit<libc::proc_fdinfo>>> {
    let file_size = size_of::<libc::proc_fdinfo>();
    // SAFETY: the null buffer requests the kernel's size estimate.
    let estimate = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, ptr::null_mut(), 0) };
    let count = usize::try_from(estimate)
        .ok()?
        .checked_div(file_size)?
        .checked_add(64)?;
    if count > MAX_DESCRIPTORS {
        return None;
    }
    let mut files = vec![MaybeUninit::<libc::proc_fdinfo>::uninit(); count];
    let bytes = i32::try_from(count * file_size).ok()?;
    // SAFETY: the buffer is valid for the supplied number of bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            files.as_mut_ptr().cast(),
            bytes,
        )
    };
    if written <= 0 || written >= bytes || usize::try_from(written).ok()? % file_size != 0 {
        return None;
    }
    files.truncate(usize::try_from(written).ok()? / file_size);
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn macos_process_vnode_layout_matches_kernel_selector() {
        assert_eq!(std::mem::offset_of!(VnodeFile, vnode), 24);
        assert_eq!(std::mem::size_of::<VnodeFile>(), 1200);
    }
}
