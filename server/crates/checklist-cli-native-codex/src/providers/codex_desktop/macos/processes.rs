use super::HostIdentity;
use crate::desktop_providers::policy::{Process, ProcessRole, ProcessScan};
use checklist_cli_native_proof::macos::{
    processes::{executable, gone, process_start},
    signature,
};
use std::{
    mem::size_of,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    ptr,
};

const MAX_PIDS: usize = 16_384;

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
        if role == ProcessRole::AppHost && !signature::verifies(pid, &file, false) {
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

pub(super) fn inspect_host(pid: u32, started_at: u64, executable: PathBuf) -> Option<HostIdentity> {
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

/// Additional restriction for an already authenticated CLI image. A command
/// line alone never establishes the thread or the workspace.
pub fn local_app_server(pid: u32) -> bool {
    arguments(pid).is_some_and(|args| direct_app_server(&args))
}

fn direct_app_server(args: &[String]) -> bool {
    args.get(1).is_some_and(|arg| arg == "app-server")
}

pub(super) fn arguments(pid: u32) -> Option<Vec<String>> {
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

pub(super) fn role(home: &Path, executable: &Path, args: &[String]) -> ProcessRole {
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

fn holds_rollout(pid: u32, rollout: &Rollout) -> Option<bool> {
    checklist_cli_native_proof::macos::files::visit(pid, |path, device, inode| {
        (device, inode) == (rollout.device, rollout.inode)
            || path.as_os_str() == rollout.path.as_os_str()
    })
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
    fn macos_process_requires_the_direct_server_subcommand() {
        let server = ["codex", "app-server", "-c", "fixture"].map(str::to_owned);
        assert!(direct_app_server(&server));
        for args in [
            ["codex", "exec", "app-server"],
            ["codex", "-c", "app-server"],
        ] {
            assert!(!direct_app_server(&args.map(str::to_owned)));
        }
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
}
