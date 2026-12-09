//! The full root path: `invoke` starts the helper, the helper drops to the provider's
//! user, reopens the pinned file through `/proc/self/fd` and copies it. It needs root with
//! the host unit's capabilities, so it is ignored by default. Run it as root with
//! `--ignored`. Without `CAP_SETUID` and `CAP_SETGID` it checks that staging fails closed.

use super::*;
use std::{
    ffi::{CStr, c_char, c_int},
    fs,
    os::unix::fs::PermissionsExt,
};

type Entry = extern "C" fn(c_int, *const *const c_char, *const *const c_char);

/// The test binary is the helper when `invoke` runs `/proc/self/exe` with `SUBCOMMAND`.
/// This entry runs before the test harness, so the harness writes nothing to descriptor 1.
#[used]
#[unsafe(link_section = ".init_array")]
static HELPER_ENTRY: Entry = helper_entry;

extern "C" fn helper_entry(argc: c_int, argv: *const *const c_char, _: *const *const c_char) {
    if argc < 2 {
        return;
    }
    // SAFETY: glibc gives each `.init_array` entry the live argv with `argc` entries.
    let first = unsafe { CStr::from_ptr(*argv.add(1)) };
    if first.to_bytes() == SUBCOMMAND.as_bytes() {
        let failed = i32::from(run().is_err());
        // SAFETY: _exit ends this helper process before the harness starts.
        unsafe { libc::_exit(failed) };
    }
}

/// `CAP_SETGID` (6) and `CAP_SETUID` (7).
const SET_IDS: u64 = (1 << 6) | (1 << 7);
const USER: (u32, u32) = (1000, 1000);

fn effective_capabilities() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("CapEff:"));
    u64::from_str_radix(line.unwrap().trim(), 16).unwrap()
}

fn stage(workspace: &OwnedFd, path: &str) -> io::Result<(File, u64, String)> {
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
    fs::remove_dir_all(&root).unwrap();
    if effective_capabilities() & SET_IDS != SET_IDS {
        assert_eq!(code(&staged.unwrap_err()), "FILE_ACCESS_REQUIRED");
        eprintln!("without CAP_SETUID and CAP_SETGID: FILE_ACCESS_REQUIRED (fail closed)");
        return;
    }
    let (mut file, size, sha256) = staged.unwrap();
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
