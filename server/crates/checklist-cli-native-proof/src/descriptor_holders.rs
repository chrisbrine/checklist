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
type Clock<'a> = &'a dyn Fn() -> Instant;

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
}

impl<'a> Scan<'a> {
    fn new(rules: &'a [HolderRule<'a>], clock: Clock<'a>) -> Self {
        Self {
            rules,
            links: rules.iter().map(|rule| rule.link).collect(),
            found: vec![false; rules.len()],
            next: 0,
            clock,
        }
    }

    /// Read the processes from `next` on with a new budget.
    fn pass(&mut self, proc: &Path, pids: &[i32], budget: Duration) -> io::Result<()> {
        let deadline = (self.clock)() + budget;
        while let Some(&pid) = pids.get(self.next) {
            let held = process_holds(proc, pid, &self.links, (deadline, self.clock))?;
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
struct OutOfTime;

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
    deadline: (Instant, Clock<'_>),
) -> io::Result<Vec<bool>> {
    let mut held = vec![false; links.len()];
    let task = proc.join(pid.to_string()).join("task");
    let Some(threads) = inventory(&task)? else {
        return Ok(held);
    };
    let mut read: Vec<i32> = Vec::new();
    for thread in threads {
        let thread = thread?;
        let Some(tid) = numeric(&thread.file_name()) else {
            continue;
        };
        if read.iter().any(|done| same_table(proc, *done, tid)) {
            continue;
        }
        if let Some(descriptors) = inventory(&thread.path().join("fd"))? {
            table_holds(descriptors, links, &mut held, deadline)?;
            read.push(tid);
        }
    }
    Ok(held)
}

fn table_holds(
    descriptors: ReadDir,
    links: &[&str],
    held: &mut [bool],
    (deadline, clock): (Instant, Clock<'_>),
) -> io::Result<()> {
    for entry in descriptors {
        if clock() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, OutOfTime));
        }
        let target = match fs::read_link(entry?.path()) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for (slot, link) in held.iter_mut().zip(links) {
            *slot |= target == Path::new(link);
        }
    }
    Ok(())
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
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn rule<'a>(allowed: &'a [i32], required: i32) -> HolderRule<'a> {
        HolderRule {
            link: "pipe:[9]",
            allowed,
            required,
        }
    }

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
    fn stepping(step: Duration) -> impl Fn() -> Instant {
        let (start, reads) = (Instant::now(), std::cell::Cell::new(0));
        move || {
            reads.set(reads.get() + 1);
            start + step * reads.get()
        }
    }

    /// A fake `/proc` tree: one descriptor table for each PID, with its links.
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

    const STEP: Duration = Duration::from_millis(10);

    /// CL-742: the first pass runs out of time at PID 20 (each descriptor read takes one
    /// step); the resumed pass reads only PID 20 with a new budget and passes. A single
    /// pass, as before CL-742, fails with `TimedOut`.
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
}
