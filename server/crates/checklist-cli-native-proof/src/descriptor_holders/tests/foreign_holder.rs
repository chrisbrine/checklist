//! CL-830: another process holds a path that the kernel cannot show, and the channel as well.
//! The long path stops no scan and hides no holder.

use super::*;
use std::{
    os::fd::{AsRawFd, OwnedFd},
    process::{Child, Command},
};

/// A process with a long path as descriptor 0 and the write end of the channel as descriptor 1.
struct Holder(Child);

impl Holder {
    fn start(long: OwnedFd, channel: io::PipeWriter) -> Self {
        let mut command = Command::new("sleep");
        Self(
            command
                .arg("60")
                .stdin(long)
                .stdout(channel)
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> i32 {
        self.0.id().cast_signed()
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Check the channel of a second process that holds `long` too: it passes when both processes may
/// hold the channel, and refuses when only this one may.
fn check_foreign_holder(long: OwnedFd) {
    let proc = Path::new("/proc");
    let (_reader, writer) = io::pipe().unwrap();
    let holder = Holder::start(long, writer.try_clone().unwrap());
    let (own, foreign) = (std::process::id().cast_signed(), holder.pid());
    let shown = fs::read_link(format!("/proc/{foreign}/fd/0")).unwrap_err();
    assert_eq!(shown.raw_os_error(), Some(libc::ENAMETOOLONG));
    let link = fs::read_link(format!("/proc/{foreign}/fd/1")).unwrap();
    let same = fs::read_link(format!("/proc/self/fd/{}", writer.as_raw_fd())).unwrap();
    assert_eq!(link, same);
    let check = |allowed: &[i32]| {
        let rules = [HolderRule {
            link: link.to_str().unwrap(),
            allowed,
            required: own,
        }];
        let budget = Duration::from_secs(5);
        settled(|| verify_rules(proc, &Scope::Only(&[own, foreign]), &rules, budget))
    };
    let both = check(&[own, foreign]);
    assert!(both.is_ok(), "{both:?}");
    let refused = check(&[own]).unwrap_err();
    assert!(is_refusal(&refused), "{refused}");
    check_answers_of_the_file_system(&link, own, foreign);
}

/// The file system of the held file answers `stat`. Whatever it says, the scan never passes over
/// the channel in the next descriptor: `ESRCH` and `ENOENT` skip only the long path, and every
/// other error stops the check.
fn check_answers_of_the_file_system(link: &Path, own: i32, foreign: i32) {
    let rules = [HolderRule {
        link: link.to_str().unwrap(),
        allowed: &[own],
        required: own,
    }];
    let answers: [(Stat, bool); 3] = [
        (|_| Err(io::Error::from_raw_os_error(libc::ESRCH)), true),
        (|_| Err(io::Error::from_raw_os_error(libc::ENOENT)), true),
        (|_| Err(io::Error::from_raw_os_error(libc::EIO)), false),
    ];
    for (stat, refuses) in answers {
        let clock = Instant::now;
        let budget = Duration::from_secs(5);
        let outcome = settled(|| {
            let mut scan = Scan::new(&rules, &clock);
            scan.stat = stat;
            scan.pass(Path::new("/proc"), &[own, foreign], budget)
        });
        assert_eq!(is_refusal(&outcome.unwrap_err()), refuses);
    }
}

#[test]
fn a_foreign_holder_behind_a_long_file_or_folder_is_still_refused() {
    let mut fixture = LongPathFixture::open();
    let file = fixture.leaf.as_ref().unwrap().try_clone().unwrap();
    check_foreign_holder(file);
    let folder = fixture.dirs.last().unwrap().try_clone().unwrap();
    check_foreign_holder(folder);
    // A deleted file keeps its long path, with a note after it.
    let deleted = fixture.leaf.take().unwrap();
    let parent = fixture.dirs.last().unwrap().as_raw_fd();
    // SAFETY: `parent` is an open folder and `name` ends with NUL.
    assert_eq!(
        unsafe { libc::unlinkat(parent, fixture.name.as_ptr(), 0) },
        0
    );
    check_foreign_holder(deleted);
}
