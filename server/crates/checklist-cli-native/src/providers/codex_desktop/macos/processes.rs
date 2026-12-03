use super::{HostIdentity, process_start};
use crate::desktop_providers::policy::{Process, ProcessRole, ProcessScan};
use std::{
    ffi::CStr,
    mem::{MaybeUninit, size_of},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
};

const MAX_PIDS: usize = 16_384;
const MAX_DESCRIPTORS: usize = 32_768;

pub(super) struct Scan {
    pub(crate) view: ProcessScan,
    pub(crate) exact_registration_holds: bool,
}

pub(super) fn observe(
    uid: u32,
    home: &Path,
    rollout: Option<&Path>,
    registered: (u32, u64),
) -> Scan {
    let mut view = ProcessScan {
        complete: false,
        host: None,
        processes: Vec::new(),
    };
    let mut registered_holds = false;
    // A concrete rollout vnode is needed to identify competing holders.
    let Some(rollout) = rollout.and_then(|path| rollout_identity(home, path)) else {
        return Scan {
            view,
            exact_registration_holds: false,
        };
    };
    let Some(pids) = pids() else {
        return Scan {
            view,
            exact_registration_holds: false,
        };
    };
    let mut hosts = Vec::new();
    view.complete = true;
    for pid in pids {
        let Some((process, host)) = inspect_process(pid, uid, home, &rollout, &mut view.complete)
        else {
            continue;
        };
        if let Some(host) = host {
            let holds = process.holds_rollout;
            registered_holds |= holds && registered == (pid, host.started_at);
            hosts.push((holds, host));
        }
        view.processes.push(process);
    }
    view.host = select_host(hosts);
    Scan {
        view,
        exact_registration_holds: registered_holds,
    }
}

fn inspect_process(
    pid: u32,
    uid: u32,
    home: &Path,
    rollout: &Rollout,
    complete: &mut bool,
) -> Option<(Process, Option<HostIdentity>)> {
    let (owner, started) = require_read(pid, process_start(pid), complete)?;
    if owner != uid {
        return None;
    }
    let file = require_read(pid, executable(pid), complete)?;
    let codex = file.file_name().is_some_and(|name| name == "codex");
    let (role, args) = if codex {
        let args = require_read(pid, arguments(pid), complete)?;
        let mut role = role(home, &file, &args);
        if role == ProcessRole::AppHost && !super::signature::verifies(pid, &file, false) {
            role = ProcessRole::OtherCodex;
        }
        (role, args)
    } else {
        (ProcessRole::Other, Vec::new())
    };
    let holds = match holds_rollout(pid, rollout) {
        Some(holds) => holds,
        None if gone(pid) => return None,
        None => {
            *complete &= !codex;
            false
        }
    };
    let current = process_start(pid).filter(|current| *current == (owner, started));
    require_read(pid, current, complete)?;
    let host = if role == ProcessRole::AppHost {
        let Some(host) = inspect_host(pid, started, file) else {
            *complete = false;
            return None;
        };
        Some(host)
    } else {
        None
    };
    Some((
        Process {
            role,
            arguments: args,
            holds_rollout: holds,
        },
        host,
    ))
}

fn require_read<T>(pid: u32, read: Option<T>, complete: &mut bool) -> Option<T> {
    if read.is_none() && !gone(pid) {
        *complete = false;
    }
    read
}

fn inspect_host(pid: u32, started_at: u64, executable: PathBuf) -> Option<HostIdentity> {
    let metadata = std::fs::symlink_metadata(&executable)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    Some(HostIdentity {
        pid,
        started_at,
        executable,
        file_device: metadata.dev(),
        file_inode: metadata.ino(),
    })
}

fn select_host(mut hosts: Vec<(bool, HostIdentity)>) -> Option<HostIdentity> {
    // A loaded thread's sole holder wins. An unloaded thread needs one
    // unambiguous app host. Selecting an arbitrary path risks the wrong app.
    let mut holders = hosts.iter().filter(|(holds, _)| *holds);
    if let Some((_, host)) = holders.next() {
        return holders.next().is_none().then(|| host.clone());
    }
    if hosts.len() == 1 {
        return hosts.pop().map(|(_, host)| host);
    }
    None
}

struct Rollout {
    device: u32,
    inode: u64,
    path: PathBuf,
}

fn rollout_identity(home: &Path, rollout: &Path) -> Option<Rollout> {
    let root = home.join(".codex/sessions").canonicalize().ok()?;
    let path = rollout.canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    let metadata = std::fs::symlink_metadata(rollout).ok()?;
    metadata.is_file().then_some(Rollout {
        device: metadata.dev() as u32,
        inode: metadata.ino(),
        path,
    })
}

pub(in crate::desktop_providers) fn gone(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 queries existence without sending a signal.
    (unsafe { libc::kill(pid, 0) }) == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn pids() -> Option<impl Iterator<Item = u32>> {
    // SAFETY: a null buffer queries the kernel's current estimated count.
    let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
    let count = usize::try_from(count).ok()?.checked_add(64)?;
    if count <= 64 || count > MAX_PIDS {
        return None;
    }
    let mut pids = vec![0_i32; count];
    let bytes = i32::try_from(size_of::<i32>() * count).ok()?;
    // SAFETY: the writable buffer is bytes long.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let filled = usize::try_from(filled).ok()?;
    if filled == 0 || filled >= count {
        return None;
    }
    pids.truncate(filled);
    Some(
        pids.into_iter()
            .filter_map(|pid| u32::try_from(pid).ok().filter(|pid| *pid > 1)),
    )
}

pub(in crate::desktop_providers) fn executable(pid: u32) -> Option<PathBuf> {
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

fn arguments(pid: u32) -> Option<Vec<String>> {
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        i32::try_from(pid).ok()?,
    ];
    let mut len = 0;
    // SAFETY: this is the kernel's read-only argv selector with a size output.
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            ptr::null_mut(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 || !(5..=4 * 1024 * 1024).contains(&len) {
        return None;
    }
    let mut bytes = vec![0; len];
    // SAFETY: the buffer was allocated to the requested size, len is its in/out limit.
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 || !(5..=bytes.len()).contains(&len) {
        return None;
    }
    parse_args(&bytes[..len])
}

fn parse_args(buf: &[u8]) -> Option<Vec<String>> {
    let (argc, rest) = buf.split_at_checked(size_of::<i32>())?;
    let argc = usize::try_from(i32::from_ne_bytes(argc.try_into().ok()?)).ok()?;
    if !(1..=4096).contains(&argc) {
        return None;
    }
    let first_nul = rest.iter().position(|b| *b == 0)?;
    let tail = &rest[first_nul..];
    let mut tail = &tail[tail.iter().position(|byte| *byte != 0)?..];
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = tail.iter().position(|b| *b == 0)?;
        // A non-UTF-8 argv still has ASCII UUID and flag bytes. Refusing
        // avoids a false clean observation.
        args.push(std::str::from_utf8(&tail[..end]).ok()?.to_owned());
        tail = &tail[end + 1..];
    }
    Some(args)
}

fn role(home: &Path, executable: &Path, args: &[String]) -> ProcessRole {
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => break,
            "-c"
            | "--config"
            | "-p"
            | "--profile"
            | "-m"
            | "--model"
            | "-C"
            | "--cd"
            | "-s"
            | "--sandbox"
            | "-a"
            | "--ask-for-approval"
            | "-i"
            | "--image"
            | "--add-dir"
            | "--enable"
            | "--disable"
            | "--analytics-default-enabled"
            | "--remote" => {
                args.next();
            }
            "exec" | "e" => return ProcessRole::Exec,
            "app-server"
                if executable.starts_with("/Applications")
                    || executable.starts_with(home.join("Applications")) =>
            {
                return ProcessRole::AppHost;
            }
            option if option.starts_with('-') => {}
            _ => break,
        }
    }
    ProcessRole::OtherCodex
}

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

fn holds_rollout(pid: u32, rollout: &Rollout) -> Option<bool> {
    let pid = i32::try_from(pid).ok()?;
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
    for file in files
        .into_iter()
        .take(usize::try_from(written).ok()? / file_size)
    {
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
        let same_name = CStr::from_bytes_until_nul(path)
            .is_ok_and(|path| path.to_bytes() == rollout.path.as_os_str().as_bytes());
        if (stat.vst_dev, stat.vst_ino) == (rollout.device, rollout.inode) || same_name {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<u8> {
        let mut buffer = (args.len() as i32).to_ne_bytes().to_vec();
        buffer.extend_from_slice(b"/Applications/Fixture.app/Contents/Resources/codex\0\0");
        for arg in args {
            buffer.extend_from_slice(arg.as_bytes());
            buffer.push(0);
        }
        buffer
    }

    #[test]
    fn macos_process_parses_only_argc_arguments() {
        let mut fixture = argv(&["codex", "-c", "fixture=true", "app-server"]);
        fixture.extend_from_slice(b"FAKE_FIXTURE_ENV=ignored\0");
        let args = parse_args(&fixture).unwrap();
        assert_eq!(args, ["codex", "-c", "fixture=true", "app-server"]);
        let home = Path::new("/Users/fixture");
        let executable = Path::new("/Applications/Fixture.app/Contents/Resources/codex");
        assert!(role(home, executable, &args) == ProcessRole::AppHost);
        let args = parse_args(&argv(&[
            "codex",
            "--profile",
            "fixture",
            "exec",
            "resume",
            "--last",
        ]))
        .unwrap();
        assert!(role(home, executable, &args) == ProcessRole::Exec);
        let mut incomplete = argv(&["codex", "exec"]);
        incomplete.pop();
        assert!(parse_args(&incomplete).is_none());
    }

    #[test]
    fn macos_process_vnode_layout_matches_kernel_selector() {
        assert_eq!(std::mem::offset_of!(VnodeFile, vnode), 24);
        assert_eq!(std::mem::size_of::<VnodeFile>(), 1200);
    }
}
