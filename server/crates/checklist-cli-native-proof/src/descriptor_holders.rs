//! Find every process that holds one or more kernel objects, from a `/proc` style inventory.
//!
//! The Linux machine broker and the container host both use this scan. The broker
//! admits one socket holder over the whole host; the container host reads only the
//! processes of one container and checks every stdio object of a channel in one pass.
//!
//! A pass that runs out of its time budget is resumed once, with a new budget, at the
//! first process that it did not finish (CL-742): a short `/proc` slowdown under load
//! costs one more budget, not an operating error. Each process is still read in full
//! before it counts, a holder outside a rule still refuses at once, and a missing
//! required holder refuses only after every process was read. A scan that runs out of
//! time twice fails as an operating error, never as a pass.

#[cfg(target_os = "linux")]
mod linux;

use std::{
    fs::{self, ReadDir},
    io,
    path::Path,
    time::{Duration, Instant},
};

/// Kernel objects such as `socket:[45]` or `pipe:[9]` and the processes that may hold them.
pub struct HolderRule<'a> {
    /// The descriptor link text, for example `pipe:[9]`.
    pub link: &'a str,
    /// Every process ID that may hold the object.
    pub allowed: &'a [i32],
    /// The process ID that must hold the object.
    pub required: i32,
}

/// The processes that one holder pass reads.
pub enum Scope<'a> {
    /// Every process in the tree.
    All,
    /// Only these process IDs. A listed process that has ended holds nothing.
    Only(&'a [i32]),
}

/// The passes of one check: the first one and one resumed pass after it ran out of time.
const SCAN_PASSES: usize = 2;

/// The clock of a scan; tests pass a fake one.
pub(super) type Clock<'a> = &'a dyn Fn() -> Instant;
/// The kind of file behind a descriptor link; tests pass a file system that answers with an error.
pub(super) type Stat = fn(&Path) -> io::Result<fs::FileType>;

/// Refuse when a process outside `allowed` holds the object, or `required` does not hold it.
pub fn verify_holders(proc: &Path, rule: &HolderRule<'_>, budget: Duration) -> io::Result<()> {
    verify_rules(proc, &Scope::All, std::slice::from_ref(rule), budget)
}

/// Check every rule in one pass over the processes of `scope`: each descriptor table
/// is read once, whatever the number of rules. Each pass gets `budget`.
pub fn verify_rules(
    proc: &Path,
    scope: &Scope<'_>,
    rules: &[HolderRule<'_>],
    budget: Duration,
) -> io::Result<()> {
    verify_rules_on(proc, scope, rules, budget, &Instant::now)
}

fn verify_rules_on(
    proc: &Path,
    scope: &Scope<'_>,
    rules: &[HolderRule<'_>],
    budget: Duration,
    clock: Clock<'_>,
) -> io::Result<()> {
    let pids = processes(proc, scope)?;
    let mut scan = Scan::new(rules, clock);
    let mut outcome = scan.pass(proc, &pids, budget);
    for _ in 1..SCAN_PASSES {
        if !outcome.as_ref().is_err_and(is_out_of_time) {
            break;
        }
        outcome = scan.pass(proc, &pids, budget);
    }
    outcome
}

/// The state of one check across its passes.
struct Scan<'a> {
    rules: &'a [HolderRule<'a>],
    links: Vec<&'a str>,
    found: Vec<bool>,
    /// The index of the first process that no pass finished.
    next: usize,
    clock: Clock<'a>,
    stat: Stat,
}

impl<'a> Scan<'a> {
    fn new(rules: &'a [HolderRule<'a>], clock: Clock<'a>) -> Self {
        Self {
            rules,
            links: rules.iter().map(|rule| rule.link).collect(),
            found: vec![false; rules.len()],
            next: 0,
            clock,
            stat: |path| fs::metadata(path).map(|meta| meta.file_type()),
        }
    }

    /// Read the processes from `next` on with a new budget.
    fn pass(&mut self, proc: &Path, pids: &[i32], budget: Duration) -> io::Result<()> {
        let deadline = (self.clock)() + budget;
        while let Some(&pid) = pids.get(self.next) {
            let reads = (deadline, self.clock, self.stat);
            let held = process_holds(proc, pid, &self.links, reads)?;
            self.record(pid, &held)?;
            self.next += 1;
        }
        self.found
            .iter()
            .all(|found| *found)
            .then_some(())
            .ok_or_else(refused)
    }

    fn record(&mut self, pid: i32, held: &[bool]) -> io::Result<()> {
        let mut holds = self.rules.iter().zip(held);
        if holds.any(|(rule, held)| *held && !rule.allowed.contains(&pid)) {
            return Err(refused());
        }
        for ((rule, held), found) in self.rules.iter().zip(held).zip(&mut self.found) {
            *found |= *held && pid == rule.required;
        }
        Ok(())
    }
}

fn processes(proc: &Path, scope: &Scope<'_>) -> io::Result<Vec<i32>> {
    match scope {
        Scope::Only(pids) => Ok(pids.to_vec()),
        Scope::All => Ok(fs::read_dir(proc)?
            .filter_map(|entry| numeric(&entry.ok()?.file_name()))
            .collect()),
    }
}

fn numeric(name: &std::ffi::OsStr) -> Option<i32> {
    name.to_str().and_then(|name| name.parse().ok())
}

fn refused() -> io::Error {
    io::Error::other(Refused)
}

/// The payload of a holder check that found a holder outside a rule or missed a
/// required holder. Every other error of a check is an operating error.
#[derive(Debug)]
struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("descriptor holder check refused")
    }
}

impl std::error::Error for Refused {}

/// Whether a holder check refused the holders, as opposed to failing to run.
pub fn is_refusal(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Refused>())
}

/// The payload of a pass that ran out of its time budget.
#[derive(Debug)]
pub(super) struct OutOfTime;

impl std::fmt::Display for OutOfTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("descriptor holder check ran out of time")
    }
}

impl std::error::Error for OutOfTime {}

fn is_out_of_time(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<OutOfTime>())
}

/// Which of `links` the process holds. Threads normally share one descriptor table;
/// a thread whose table the kernel reports as one already read is skipped.
fn process_holds(
    proc: &Path,
    pid: i32,
    links: &[&str],
    reads: (Instant, Clock<'_>, Stat),
) -> io::Result<Vec<bool>> {
    let mut held = vec![false; links.len()];
    let task = proc.join(pid.to_string()).join("task");
    let Some(threads) = inventory(&task)? else {
        return Ok(held);
    };
    let mut read: Vec<i32> = Vec::new();
    for thread in threads {
        let Some(thread) = next_entry(thread)? else {
            break;
        };
        let Some(tid) = numeric(&thread.file_name()) else {
            continue;
        };
        if read.iter().any(|done| same_table(proc, *done, tid)) {
            continue;
        }
        if scan_thread_table(proc, &thread.path(), links, &mut held, reads)? {
            read.push(tid);
        }
    }
    Ok(held)
}

#[cfg(target_os = "linux")]
use linux::scan_thread_table;

#[cfg(not(target_os = "linux"))]
fn scan_thread_table(
    proc: &Path,
    thread_dir: &Path,
    links: &[&str],
    held: &mut [bool],
    reads: (Instant, Clock<'_>, Stat),
) -> io::Result<bool> {
    let Some(descriptors) = inventory(&thread_dir.join("fd"))? else {
        return Ok(false);
    };
    table_holds(proc, descriptors, links, held, reads)
}

fn next_entry(entry: io::Result<fs::DirEntry>) -> io::Result<Option<fs::DirEntry>> {
    match entry {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if vanished(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) enum DescriptorRead {
    #[cfg(not(target_os = "linux"))]
    Target(std::path::PathBuf),
    Skip,
    #[cfg(not(target_os = "linux"))]
    ThreadVanished,
}

#[cfg(not(target_os = "linux"))]
fn table_holds(
    proc: &Path,
    descriptors: ReadDir,
    links: &[&str],
    held: &mut [bool],
    (deadline, clock, stat): (Instant, Clock<'_>, Stat),
) -> io::Result<bool> {
    for entry in descriptors {
        if clock() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, OutOfTime));
        }
        let Some(entry) = next_entry(entry)? else {
            return Ok(false);
        };
        let target = match read_descriptor_target(proc, &entry.path(), links, stat)? {
            DescriptorRead::Target(target) => target,
            DescriptorRead::Skip => continue,
            DescriptorRead::ThreadVanished => return Ok(false),
        };
        for (slot, link) in held.iter_mut().zip(links) {
            *slot |= target == Path::new(link);
        }
    }
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
fn read_descriptor_target(
    proc: &Path,
    path: &Path,
    links: &[&str],
    stat: Stat,
) -> io::Result<DescriptorRead> {
    match fs::read_link(path) {
        Ok(target) => Ok(DescriptorRead::Target(target)),
        Err(error) if is_esrch(&error) => Ok(DescriptorRead::ThreadVanished),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(DescriptorRead::Skip),
        Err(error) => match check_long_non_ipc((proc, path), &error, links, stat) {
            Some(disposition) => Ok(disposition),
            None => Err(error),
        },
    }
}

/// On Linux `/proc/<pid>/fd/<n>`, `readlink` calls `d_path()`, which returns `ENAMETOOLONG`
/// when an open regular file or directory has a path longer than `PATH_MAX` (4096 bytes).
/// Kernel IPC objects (`pipe:[ino]`, `socket:[ino]`) never exceed ~30 bytes; verify via
/// `stat(2)` on the real `/proc` magic link (no path resolution) that the fd is neither a
/// FIFO nor a socket before skipping it.
///
/// `stat` follows the link, so the file system of the held file gives its answer, and an error of
/// it says nothing about the thread. For `ESRCH` and `ENOENT` the scan skips this one descriptor and
/// reads on, as for a descriptor that was closed. Any other error, for example `EIO`, ends the scan
/// with the first error, so the host refuses.
#[cfg(target_os = "linux")]
pub(super) fn check_long_non_ipc(
    (proc, path): (&Path, &Path),
    error: &io::Error,
    links: &[&str],
    stat: Stat,
) -> Option<DescriptorRead> {
    use std::os::unix::fs::FileTypeExt;
    if proc != Path::new("/proc")
        || error.raw_os_error() != Some(libc::ENAMETOOLONG)
        || !links
            .iter()
            .all(|link| link.starts_with("pipe:[") || link.starts_with("socket:["))
    {
        return None;
    }
    match stat(path) {
        Ok(kind) if !kind.is_fifo() && !kind.is_socket() => Some(DescriptorRead::Skip),
        Err(err) if vanished(&err) => Some(DescriptorRead::Skip),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
fn check_long_non_ipc(
    _: (&Path, &Path),
    _: &io::Error,
    _: &[&str],
    _: Stat,
) -> Option<DescriptorRead> {
    None
}

pub(super) fn vanished(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || is_esrch(error)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn is_esrch(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn is_esrch(_: &io::Error) -> bool {
    false
}

/// `kcmp(KCMP_FILES)`: the two tasks share one descriptor table. Only the real
/// `/proc` names kernel tasks; any other tree, an error or another kernel reads both.
#[cfg(target_os = "linux")]
fn same_table(proc: &Path, first: i32, second: i32) -> bool {
    const KCMP_FILES: libc::c_long = 2;
    // SAFETY: kcmp only compares two kernel objects; it takes no pointer.
    proc == Path::new("/proc")
        && unsafe { libc::syscall(libc::SYS_kcmp, first, second, KCMP_FILES, 0, 0) } == 0
}

#[cfg(not(target_os = "linux"))]
fn same_table(_: &Path, _: i32, _: i32) -> bool {
    false
}

fn inventory(path: &Path) -> io::Result<Option<ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if vanished(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
