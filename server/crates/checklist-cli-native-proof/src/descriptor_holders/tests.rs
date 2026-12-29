#[cfg(target_os = "linux")]
mod foreign_holder;

use super::*;
#[cfg(unix)]
use std::os::unix::fs::symlink;

#[cfg(unix)]
fn rule<'a>(allowed: &'a [i32], required: i32) -> HolderRule<'a> {
    HolderRule {
        link: "pipe:[9]",
        allowed,
        required,
    }
}

#[cfg(unix)]
#[test]
fn holders_admit_only_the_allowed_set_with_the_required_holder() {
    let root = std::env::temp_dir().join(format!("cl-holders-{}", uuid::Uuid::new_v4()));
    for path in ["10/task/10/fd", "20/task/21/fd", "30/task/30/fd"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    symlink("pipe:[9]", root.join("10/task/10/fd/1")).unwrap();
    symlink("pipe:[9]", root.join("20/task/21/fd/0")).unwrap();
    let budget = Duration::from_millis(750);
    let both = verify_holders(&root, &rule(&[10, 20], 10), budget);
    let missing_required = verify_holders(&root, &rule(&[10, 20, 40], 40), budget);
    let extra = verify_holders(&root, &rule(&[10], 10), budget);
    symlink("pipe:[9]", root.join("30/task/30/fd/4")).unwrap();
    let third = verify_holders(&root, &rule(&[10, 20], 10), budget);
    fs::remove_dir_all(root).unwrap();
    assert!(both.is_ok());
    assert!(missing_required.is_err());
    assert!(extra.is_err());
    assert!(third.is_err());
}

#[cfg(unix)]
#[test]
fn one_pass_checks_every_rule_and_reads_only_the_scope() {
    let root = std::env::temp_dir().join(format!("cl-holders-{}", uuid::Uuid::new_v4()));
    for path in [
        "10/task/10/fd",
        "20/task/20/fd",
        "20/task/22/fd",
        "30/task/30/fd",
    ] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    symlink("pipe:[9]", root.join("10/task/10/fd/1")).unwrap();
    symlink("socket:[7]", root.join("20/task/22/fd/0")).unwrap();
    symlink("pipe:[9]", root.join("30/task/30/fd/4")).unwrap();
    let rules = [
        rule(&[10], 10),
        HolderRule {
            link: "socket:[7]",
            allowed: &[20],
            required: 20,
        },
    ];
    let budget = Duration::from_millis(750);
    let check = |pids: &[i32]| verify_rules(&root, &Scope::Only(pids), &rules, budget);
    let scoped = check(&[10, 20]);
    let ended_listed = check(&[10, 20, 99]);
    let outside_read = check(&[10, 20, 30]);
    let required_unread = check(&[10]);
    let all = verify_rules(&root, &Scope::All, &rules, budget);
    fs::remove_dir_all(&root).unwrap();
    assert!(scoped.is_ok(), "a holder outside the scope is not read");
    assert!(
        ended_listed.is_ok(),
        "a listed process that ended holds nothing"
    );
    assert!(outside_read.is_err(), "a holder inside the scope is found");
    assert!(required_unread.is_err());
    assert!(all.is_err());
}

#[cfg(unix)]
#[test]
fn duplicate_links_mark_every_matching_rule_held() {
    let root = std::env::temp_dir().join(format!("cl-holders-{}", uuid::Uuid::new_v4()));
    for path in ["10/task/10/fd", "20/task/20/fd"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    symlink("socket:[7]", root.join("10/task/10/fd/3")).unwrap();
    let rules = [
        HolderRule {
            link: "socket:[7]",
            allowed: &[10, 20],
            required: 10,
        },
        HolderRule {
            link: "socket:[7]",
            allowed: &[10],
            required: 10,
        },
    ];
    let budget = Duration::from_millis(750);
    let ok = verify_rules(&root, &Scope::Only(&[10, 20]), &rules, budget);
    symlink("socket:[7]", root.join("20/task/20/fd/4")).unwrap();
    let refused = verify_rules(&root, &Scope::Only(&[10, 20]), &rules, budget);
    fs::remove_dir_all(&root).unwrap();
    assert!(ok.is_ok());
    assert!(refused.is_err());
}

/// A clock that moves `step` forward each time a scan reads it.
#[cfg(unix)]
fn stepping(step: Duration) -> impl Fn() -> Instant {
    let (start, reads) = (Instant::now(), std::cell::Cell::new(0));
    move || {
        reads.set(reads.get() + 1);
        start + step * reads.get()
    }
}

/// A fake `/proc` tree: one descriptor table for each PID, with its links.
#[cfg(unix)]
fn fake_proc(tables: &[(i32, &[&str])]) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cl-holders-{}", uuid::Uuid::new_v4()));
    for (pid, links) in tables {
        let fd = root.join(format!("{pid}/task/{pid}/fd"));
        fs::create_dir_all(&fd).unwrap();
        let named = links.iter().enumerate();
        named.for_each(|(number, link)| symlink(link, fd.join(number.to_string())).unwrap());
    }
    root
}

#[cfg(unix)]
const STEP: Duration = Duration::from_millis(10);

/// CL-742: the first pass runs out of time at PID 20 (each descriptor read takes one
/// step); the resumed pass reads only PID 20 with a new budget and passes. A single
/// pass, as before CL-742, fails with `TimedOut`.
#[cfg(unix)]
#[test]
fn a_pass_that_runs_out_of_time_resumes_and_passes() {
    let root = fake_proc(&[(10, &["pipe:[9]"]), (20, &["pipe:[9]"])]);
    let scope = Scope::Only(&[10, 20]);
    let rules = [rule(&[10, 20], 10)];
    let budget = STEP + STEP / 2;
    let clock = stepping(STEP);
    let single = Scan::new(&rules, &clock).pass(&root, &[10, 20], budget);
    let resumed = verify_rules_on(&root, &scope, &rules, budget, &stepping(STEP));
    fs::remove_dir_all(&root).unwrap();
    assert!(single.is_err_and(|error| is_out_of_time(&error)));
    assert!(resumed.is_ok(), "{resumed:?}");
}

/// A check that runs out of time in both passes fails as an operating error.
#[cfg(unix)]
#[test]
fn a_check_that_runs_out_of_time_twice_is_an_operating_error() {
    let root = fake_proc(&[(10, &["pipe:[9]"])]);
    let budget = STEP / 2;
    let rules = [rule(&[10], 10)];
    let outcome = verify_rules_on(&root, &Scope::Only(&[10]), &rules, budget, &stepping(STEP));
    fs::remove_dir_all(&root).unwrap();
    let error = outcome.unwrap_err();
    assert!(!is_refusal(&error));
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(error.to_string(), "descriptor holder check ran out of time");
}

/// A resumed pass keeps the refusal semantics: a holder outside the rule refuses, and
/// a required holder that no process holds refuses after the last process.
#[cfg(unix)]
#[test]
fn a_resumed_pass_still_refuses_an_extra_or_a_missing_holder() {
    let tables: [(i32, &[&str]); 3] = [
        (10, &["pipe:[9]"]),
        (20, &["socket:[1]"]),
        (30, &["pipe:[9]"]),
    ];
    let root = fake_proc(&tables);
    let budget = STEP * 2 + STEP / 2;
    let check = |rules: &[HolderRule<'_>], pids: &[i32]| {
        verify_rules_on(&root, &Scope::Only(pids), rules, budget, &stepping(STEP))
    };
    let extra = check(&[rule(&[10], 10)], &[10, 20, 30]);
    let missing = check(&[rule(&[10, 20, 30, 40], 40)], &[10, 20, 30]);
    fs::remove_dir_all(&root).unwrap();
    assert!(extra.is_err_and(|error| is_refusal(&error)));
    assert!(missing.is_err_and(|error| is_refusal(&error)));
}

#[test]
fn vanished_matches_not_found_and_esrch_only() {
    assert!(vanished(&io::Error::from(io::ErrorKind::NotFound)));
    assert!(!vanished(&io::Error::from(io::ErrorKind::PermissionDenied)));
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        assert!(vanished(&io::Error::from_raw_os_error(libc::ESRCH)));
        assert!(!vanished(&io::Error::from_raw_os_error(libc::EACCES)));
    }
}

#[cfg(target_os = "linux")]
struct LongPathFixture {
    base: std::path::PathBuf,
    dirs: Vec<std::os::fd::OwnedFd>,
    leaf: Option<std::os::fd::OwnedFd>,
    seg: std::ffi::CString,
    name: std::ffi::CString,
}

#[cfg(target_os = "linux")]
impl LongPathFixture {
    fn open() -> Self {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let base = std::env::temp_dir().join(format!("cl-longpath-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&base).unwrap();
        let mut fixture = Self {
            base,
            dirs: Vec::with_capacity(26),
            leaf: None,
            seg: CString::new("a".repeat(200)).unwrap(),
            name: CString::new("leaf.txt").unwrap(),
        };
        let base_c = CString::new(fixture.base.to_str().unwrap()).unwrap();
        let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        // SAFETY: valid CString paths and flags; returned fds checked >= 0 before OwnedFd::from_raw_fd.
        unsafe {
            let root_fd = libc::open(base_c.as_ptr(), dir_flags);
            assert!(root_fd >= 0);
            fixture.dirs.push(OwnedFd::from_raw_fd(root_fd));
            for _ in 0..25 {
                let cur = fixture.dirs.last().unwrap().as_raw_fd();
                assert_eq!(libc::mkdirat(cur, fixture.seg.as_ptr(), 0o700), 0);
                let next = libc::openat(cur, fixture.seg.as_ptr(), dir_flags);
                assert!(next >= 0);
                fixture.dirs.push(OwnedFd::from_raw_fd(next));
            }
            let fd = libc::openat(
                fixture.dirs.last().unwrap().as_raw_fd(),
                fixture.name.as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            );
            assert!(fd >= 0);
            fixture.leaf = Some(OwnedFd::from_raw_fd(fd));
        }
        fixture
    }
}

#[cfg(target_os = "linux")]
impl Drop for LongPathFixture {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        if let Some(last) = self.dirs.last() {
            // SAFETY: `last` is an open directory OwnedFd and `name` is NUL-terminated.
            unsafe { libc::unlinkat(last.as_raw_fd(), self.name.as_ptr(), 0) };
        }
        while self.dirs.len() > 1 {
            let _ = self.dirs.pop();
            let parent = self.dirs[self.dirs.len() - 1].as_raw_fd();
            // SAFETY: `parent` is an open directory OwnedFd and `seg` is NUL-terminated.
            unsafe { libc::unlinkat(parent, self.seg.as_ptr(), libc::AT_REMOVEDIR) };
        }
        self.dirs.clear();
        let _ = fs::remove_dir(&self.base);
    }
}

/// Check this process again while a thread of another test ends during the check: `readlink` on
/// one of its descriptors then answers `EACCES` to a normal user (not to root with the
/// capabilities of the live unit).
#[cfg(target_os = "linux")]
fn settled(check: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let ends = |error: &io::Error| error.kind() == io::ErrorKind::PermissionDenied;
    let mut outcome = check();
    while outcome.as_ref().is_err_and(ends) && Instant::now() < deadline {
        outcome = check();
    }
    outcome
}

#[cfg(target_os = "linux")]
#[test]
fn long_non_ipc_descriptor_is_skipped_without_weakening_holder_checks() {
    use std::os::fd::AsRawFd;
    let fixture = LongPathFixture::open();
    let long_fd_path = format!(
        "/proc/self/fd/{}",
        fixture.leaf.as_ref().unwrap().as_raw_fd()
    );
    let read_err = fs::read_link(&long_fd_path).unwrap_err();
    assert_eq!(read_err.raw_os_error(), Some(libc::ENAMETOOLONG));

    let (reader, _writer) = io::pipe().unwrap();
    let pipe_link = fs::read_link(format!("/proc/self/fd/{}", reader.as_raw_fd()))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let pid = std::process::id() as i32;
    let real_proc = Path::new("/proc");
    let allowed = [HolderRule {
        link: &pipe_link,
        allowed: &[pid],
        required: pid,
    }];
    let budget = Duration::from_secs(2);
    settled(|| verify_rules(real_proc, &Scope::Only(&[pid]), &allowed, budget))
        .expect("long regular-file fd must not fail pipe holder check");

    let forbidden = [HolderRule {
        link: &pipe_link,
        allowed: &[],
        required: pid,
    }];
    let refused = settled(|| verify_rules(real_proc, &Scope::Only(&[pid]), &forbidden, budget));
    let refused = refused.unwrap_err();
    assert!(is_refusal(&refused));
}

#[cfg(target_os = "linux")]
#[test]
fn check_long_non_ipc_fails_closed_for_ipc_fake_proc_and_other_errors() {
    use std::os::fd::AsRawFd;
    let real_proc = Path::new("/proc");
    let too_long = io::Error::from_raw_os_error(libc::ENAMETOOLONG);
    let eacces = io::Error::from_raw_os_error(libc::EACCES);
    let (reader, _writer) = io::pipe().unwrap();
    let pipe_fd_path = format!("/proc/self/fd/{}", reader.as_raw_fd());
    let self_exe = Path::new("/proc/self/exe");
    let stat: Stat = |path| fs::metadata(path).map(|meta| meta.file_type());
    let check = |entry, error, links: &[&str]| check_long_non_ipc(entry, error, links, stat);

    assert!(check((real_proc, self_exe), &too_long, &["/not/an/ipc/link"]).is_none());
    assert!(check((real_proc, self_exe), &eacces, &["pipe:[9]"]).is_none());
    let pipe = Path::new(&pipe_fd_path);
    assert!(check((real_proc, pipe), &too_long, &["pipe:[9]"]).is_none());

    let fake = fake_proc(&[(10, &["pipe:[9]"])]);
    let entry = fake.join("10/task/10/fd/0");
    assert!(check((&fake, &entry), &too_long, &["pipe:[9]"]).is_none());
    fs::remove_dir_all(&fake).unwrap();
}

/// Run as root on the target host: `--ignored --nocapture measure_full_proc_scan`.
#[test]
#[ignore = "reads the real /proc; a timing measure, not a check"]
fn measure_full_proc_scan() {
    let none = HolderRule {
        link: "pipe:[0]",
        allowed: &[],
        required: 0,
    };
    for _ in 0..5 {
        let start = Instant::now();
        let result = verify_holders(Path::new("/proc"), &none, Duration::from_secs(30));
        eprintln!("full /proc holder scan: {:?} {result:?}", start.elapsed());
    }
}
