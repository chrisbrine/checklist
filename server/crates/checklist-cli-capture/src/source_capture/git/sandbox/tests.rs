use super::*;
use std::{
    net::TcpListener,
    os::linux::net::SocketAddrExt,
    os::unix::{
        net::{SocketAddr, UnixListener},
        process::CommandExt,
    },
    process::Command,
};

/// The probed call succeeded in the child.
const ALLOWED: i32 = libc::EALREADY;

fn sandbox() -> Sandbox {
    let root = File::open("/tmp").unwrap();
    // SAFETY: geteuid has no preconditions.
    let owner = unsafe { libc::geteuid() };
    let (_, git) = trusted(Path::new("/usr/bin/git"), owner).unwrap();
    Sandbox::new(&root, &git).unwrap()
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Run `probe` in a forked child, after the sandbox when one is given. The
/// probe returns ALLOWED or the errno of its refused call. The child never
/// executes a program: pre_exec always fails and reports that number.
fn in_child(sandbox: Option<Sandbox>, probe: impl Fn() -> i32 + Send + Sync + 'static) -> i32 {
    let mut command = Command::new("/usr/bin/git");
    // SAFETY: the callback makes system calls only; the probe allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if let Some(sandbox) = &sandbox {
                sandbox.restrict()?;
            }
            Err(io::Error::from_raw_os_error(probe()))
        });
    }
    match command.spawn() {
        Ok(mut child) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the probe child executed a program");
        }
        Err(error) => error.raw_os_error().expect("probe errno"),
    }
}

fn tcp_connect(port: u16) -> impl Fn() -> i32 + Send + Sync + 'static {
    let address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_be_bytes([127, 0, 0, 1]).to_be(),
        },
        sin_zero: [0; 8],
    };
    move || {
        // SAFETY: the socket call and the stack address need no allocation.
        unsafe {
            let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            let length = size_of::<libc::sockaddr_in>() as libc::socklen_t;
            if socket >= 0 && libc::connect(socket, (&raw const address).cast(), length) == 0 {
                return ALLOWED;
            }
        }
        errno()
    }
}

fn abstract_connect(name: &[u8]) -> impl Fn() -> i32 + Send + Sync + 'static {
    // SAFETY: sockaddr_un is plain data; zero is a valid value.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path[1..].iter_mut().zip(name) {
        *slot = *byte as libc::c_char;
    }
    let length = (size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
    move || {
        // SAFETY: the socket call and the stack address need no allocation.
        unsafe {
            let socket = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            if socket >= 0 && libc::connect(socket, (&raw const address).cast(), length) == 0 {
                return ALLOWED;
            }
        }
        errno()
    }
}

fn signal_parent() -> impl Fn() -> i32 + Send + Sync + 'static {
    // SAFETY: getpid has no preconditions.
    let parent = unsafe { libc::getpid() };
    // SAFETY: signal 0 only checks permission to signal the test process.
    move || match unsafe { libc::kill(parent, 0) } {
        0 => ALLOWED,
        _ => errno(),
    }
}

#[test]
fn ruleset_size_and_rights_follow_the_abi() {
    for (abi, size, net, scoped) in [
        (3, 8, 0, 0),
        (4, 16, 3, 0),
        (5, 16, 3, 0),
        (6, 24, 3, 3),
        (8, 24, 3, 3),
    ] {
        let (attr, length) = RulesetAttr::for_abi(abi);
        assert_eq!(length, size, "ABI {abi}");
        assert_eq!(attr.handled_access_fs, V1_ACCESS | REFER | TRUNCATE);
        assert_eq!(attr.handled_access_net, net, "ABI {abi}");
        assert_eq!(attr.scoped, scoped, "ABI {abi}");
    }
}

#[test]
fn sandboxed_child_cannot_connect_or_bind_tcp() {
    let abi = abi().unwrap();
    if abi < 4 {
        eprintln!("Skipped: Landlock ABI {abi} has no TCP rights (ABI 4 adds them).");
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_eq!(in_child(None, tcp_connect(port)), ALLOWED);
    assert_eq!(in_child(Some(sandbox()), tcp_connect(port)), libc::EACCES);
}

#[test]
fn sandboxed_child_cannot_signal_or_reach_abstract_sockets() {
    let abi = abi().unwrap();
    if abi < 6 {
        eprintln!("Skipped: Landlock ABI {abi} has no scopes (ABI 6 adds them).");
        return;
    }
    let name = format!("checklist-capture-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    let _listener = UnixListener::bind_addr(&address).unwrap();
    assert_eq!(in_child(None, abstract_connect(name.as_bytes())), ALLOWED);
    assert_eq!(in_child(None, signal_parent()), ALLOWED);
    let denied = in_child(Some(sandbox()), abstract_connect(name.as_bytes()));
    assert_eq!(denied, libc::EPERM);
    assert_eq!(in_child(Some(sandbox()), signal_parent()), libc::EPERM);
}

fn kill_on_parent_exit() -> i32 {
    let mut signal: libc::c_int = 0;
    // SAFETY: PR_GET_PDEATHSIG writes one int to the live stack slot.
    unsafe { libc::prctl(libc::PR_GET_PDEATHSIG, &raw mut signal) };
    if signal == libc::SIGKILL {
        ALLOWED
    } else {
        libc::EINVAL
    }
}

fn bound_to(expected: libc::pid_t) -> impl Fn() -> i32 + Send + Sync + 'static {
    move || match bind_to_parent(expected) {
        Ok(()) => kill_on_parent_exit(),
        Err(error) => error.raw_os_error().unwrap_or(0),
    }
}

#[test]
fn git_child_is_bound_to_its_parent() {
    // SAFETY: getpid has no preconditions.
    let parent = unsafe { libc::getpid() };
    assert_eq!(in_child(None, bound_to(parent)), ALLOWED);
    assert_eq!(in_child(None, bound_to(parent + 1)), libc::ESRCH);
}
