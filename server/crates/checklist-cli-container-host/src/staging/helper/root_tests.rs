//! The full root path: `invoke` starts the helper, the helper drops to the provider's
//! user, reopens the pinned file through `/proc/self/fd` and copies it. It needs root with
//! the host unit's capabilities, so it is ignored by default. Run it as root with
//! `--ignored`. Without `CAP_SETUID` and `CAP_SETGID` it checks that staging fails closed.
//! The source tests capture a Git repository the same way, and check the helper's new
//! network namespace (`CAP_SYS_ADMIN`, bit 21).

use super::*;
use std::{
    ffi::{CStr, c_char, c_int},
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
};

type Entry = extern "C" fn(c_int, *const *const c_char, *const *const c_char);

/// The test binary is the helper when `invoke` runs `/proc/self/exe` with `SUBCOMMAND`.
/// This entry runs before the test harness, so the harness writes nothing to descriptor 1.
#[used]
#[unsafe(link_section = ".init_array")]
static HELPER_ENTRY: Entry = helper_entry;
const MEMORY_TEST: &[u8] = b"checklist-test-helper-memory";

extern "C" fn helper_entry(argc: c_int, argv: *const *const c_char, _: *const *const c_char) {
    if argc < 2 {
        return;
    }
    // SAFETY: glibc gives each `.init_array` entry the live argv with `argc` entries.
    let first = unsafe { CStr::from_ptr(*argv.add(1)) };
    if first.to_bytes() == MEMORY_TEST {
        memory_probe();
    }
    if first.to_bytes() == SUBCOMMAND.as_bytes() {
        let failed = i32::from(run().is_err());
        // SAFETY: _exit ends this helper process before the harness starts.
        unsafe { libc::_exit(failed) };
    }
}

fn memory_probe() -> ! {
    let limit = memory::ADDRESS_SPACE;
    let mut actual = libc::rlimit64 {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: actual is writable storage for the process limit.
    let read = unsafe { libc::getrlimit64(libc::RLIMIT_AS, &mut actual) };
    let size = usize::try_from(limit + 1).unwrap();
    if read == 0
        && (actual.rlim_cur, actual.rlim_max) == (limit, limit)
        && Vec::<u8>::new().try_reserve_exact(size).is_err()
    {
        std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(size).unwrap());
    }
    // SAFETY: exit without running the test harness if the expected limit did not apply.
    unsafe { libc::_exit(42) }
}

/// `CAP_SETGID` (6) and `CAP_SETUID` (7).
const SET_IDS: u64 = (1 << 6) | (1 << 7);
const USER: (u32, u32) = (1000, 1000);

fn effective_capabilities() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("CapEff:"));
    u64::from_str_radix(line.unwrap().trim(), 16).unwrap()
}

fn stage(workspace: &OwnedFd, path: &str) -> io::Result<(StagedFile, u64, String)> {
    let request = Request {
        user: USER,
        path: path.into(),
        limit: 1024,
        budget_ms: 5_000,
    };
    invoke(&request, workspace)
}

#[test]
#[ignore = "needs root with the container host unit's capabilities; run with --ignored"]
fn root_stages_a_file_only_as_the_provider_user() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("skipped: the root staging test needs root");
        return;
    }
    let root = std::env::temp_dir().join(format!("cl-stage-root-{}", uuid::Uuid::new_v4()));
    let directory = root.join("workspace");
    fs::create_dir_all(&directory).unwrap();
    let bytes = b"\x89PNG\r\n\x1a\nroot path\xff";
    for (name, mode) in [("open.png", 0o644), ("root-only.txt", 0o600)] {
        fs::write(directory.join(name), bytes).unwrap();
        fs::set_permissions(directory.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    let workspace = OwnedFd::from(File::open(&directory).unwrap());
    let staged = stage(&workspace, "open.png");
    let root_only = stage(&workspace, "root-only.txt");
    if effective_capabilities() & SET_IDS != SET_IDS {
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(code(&staged.unwrap_err()), "FILE_ACCESS_REQUIRED");
        eprintln!("without CAP_SETUID and CAP_SETGID: FILE_ACCESS_REQUIRED (fail closed)");
        return;
    }
    let (mut file, size, sha256) = staged.unwrap();
    let second = stage(&workspace, "open.png").unwrap();
    assert_eq!(
        stage(&workspace, "open.png").unwrap_err().to_string(),
        "SOURCE_CAPTURE_IN_PROGRESS"
    );
    drop(second);
    assert!(stage(&workspace, "open.png").is_ok());
    fs::remove_dir_all(&root).unwrap();
    let mut copied = Vec::new();
    file.read_to_end(&mut copied).unwrap();
    let expected = digest::digest(&digest::SHA256, bytes);
    let hex: String = expected
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        (copied.as_slice(), size, sha256),
        (&bytes[..], bytes.len() as u64, hex)
    );
    // Root owns the file with mode 0600: only a helper that runs as 1000 cannot read it.
    assert_eq!(code(&root_only.unwrap_err()), "FILE_ACCESS_REQUIRED");
    eprintln!("root path staged as {USER:?}; a root-only file was refused");
}

/// A committed repository at `<tmp>/<id>/repo`, made by `owner` and readable by all. The
/// unit has no `CAP_CHOWN`, so the owner's own Git makes it.
fn repository(owner: u32) -> (PathBuf, String, (u64, u64)) {
    let base = std::env::temp_dir().join(format!("cl-source-root-{}", uuid::Uuid::new_v4()));
    let repo = base.join("repo");
    let script = "mkdir -p \"$1\" && cd \"$1\" && echo tracked > tracked.txt \
        && git init -q && git add tracked.txt \
        && git -c user.email=f@example.test -c user.name=F commit -q -m fixture \
        && chmod -R a+rX \"$2\"";
    let made = Command::new("/bin/sh")
        .args(["-c", script, "fixture"])
        .arg(&repo)
        .arg(&base)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .uid(owner)
        .gid(owner)
        .status()
        .unwrap();
    assert!(made.success(), "fixture repository as {owner}");
    let seen = fs::metadata(&repo).unwrap();
    (
        base,
        repo.to_str().unwrap().to_owned(),
        (seen.dev(), seen.ino()),
    )
}

/// Remove a fixture as its owner: the unit has no `CAP_DAC_OVERRIDE`.
fn remove_as(owner: u32, base: &PathBuf) {
    let removed = Command::new("rm")
        .arg("-rf")
        .arg(base)
        .uid(owner)
        .gid(owner)
        .status();
    assert!(removed.unwrap().success(), "remove {}", base.display());
}

fn capture_as_provider(path: &str, pin: (u64, u64)) -> io::Result<(StagedFile, CapturedSource)> {
    invoke_source(source_request(path, pin), reserve_source()?)
}

fn source_request(path: &str, pin: (u64, u64)) -> SourceRequest {
    SourceRequest {
        user: USER,
        workspace_path: path.to_owned(),
        pin,
        include_paths: Vec::new(),
        additional_paths: Vec::new(),
        budget_ms: 20_000,
    }
}

#[test]
#[ignore = "needs root with the container host unit's capabilities; run with --ignored"]
fn root_captures_a_git_workspace_only_as_the_provider_user() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("skipped: the root capture test needs root");
        return;
    }
    let (base, path, pin) = repository(USER.0);
    let captured = capture_as_provider(&path, pin);
    remove_as(USER.0, &base);
    let needed = SET_IDS | (1 << 21);
    if effective_capabilities() & needed != needed {
        assert!(
            captured.is_err(),
            "without CAP_SETUID, CAP_SETGID or CAP_SYS_ADMIN"
        );
        eprintln!(
            "without the unit's capabilities: {} (fail closed)",
            captured.err().unwrap()
        );
        return;
    }
    let (file, captured) = captured.unwrap();
    let report = serde_json::to_value(&captured).unwrap();
    assert_eq!(
        report["bytes"].as_u64(),
        Some(file.metadata().unwrap().len())
    );
    eprintln!("captured as {USER:?}: {report}");
}

#[test]
#[ignore = "needs root with the container host unit's capabilities; run with --ignored"]
fn source_helper_reports_an_allocation_abort_and_the_host_can_capture_again() {
    use std::os::unix::ffi::OsStrExt;

    let (base, path, pin) = repository(USER.0);
    let request = source_request(&path, pin);
    let mut probe = Command::new("/proc/self/exe");
    probe.arg(std::ffi::OsStr::from_bytes(MEMORY_TEST));
    // SAFETY: prepare confines only this child and uses only system calls.
    unsafe { probe.pre_exec(|| prepare_linux_child(None, WORKSPACE_FD, true, memory::limit)) };
    let probe = probe.output().unwrap();
    let refused = read_report(&Job::Source(request), probe.status, &probe.stderr)
        .err()
        .unwrap();
    assert_eq!(code(&refused), "SOURCE_CAPTURE_HELPER_ABORTED");
    let recovered = capture_as_provider(&path, pin);
    remove_as(USER.0, &base);
    assert!(recovered.is_ok());
}

#[test]
#[ignore = "needs root with CAP_SYS_ADMIN; run with --ignored"]
fn the_source_helper_runs_in_an_empty_network_namespace() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 || effective_capabilities() & (1 << 21) == 0 {
        eprintln!("skipped: the network namespace test needs root with CAP_SYS_ADMIN");
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let probe = |isolate: bool| {
        let script = format!(
            "tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\\n' ' '; \
             (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && echo connected || echo refused"
        );
        let mut command = Command::new("/bin/bash");
        command.args(["-c", &script]).process_group(0);
        // SAFETY: the same pre-exec step as the helper's spawn.
        unsafe {
            command
                .pre_exec(move || prepare_linux_child(None, WORKSPACE_FD, isolate, memory::limit))
        };
        String::from_utf8(command.output().unwrap().stdout).unwrap()
    };
    let outside = probe(false);
    let inside = probe(true);
    eprintln!("outside: {outside}; helper namespace: {inside}");
    assert!(outside.ends_with("connected\n"));
    assert_eq!(inside, "lo refused\n");
}
