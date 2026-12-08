use super::*;
use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const A: Endpoint = Endpoint(10, 20);
const B: Endpoint = Endpoint(11, 21);

fn only(pids: &[i32]) -> impl FnMut() -> io::Result<Vec<i32>> + '_ {
    move || Ok(pids.to_vec())
}

fn reports(table: &[(i32, Endpoint)]) -> impl FnMut(i32) -> io::Result<Vec<Endpoint>> + '_ {
    move |pid| {
        let held = table.iter().filter(|(holder, _)| *holder == pid);
        Ok(held.map(|(_, endpoint)| *endpoint).collect())
    }
}

fn own_pid() -> i32 {
    std::process::id() as i32
}

/// Another account's table is unreadable without root: count it as holding nothing.
fn user_readable(kind: Kind) -> impl FnMut(i32) -> io::Result<Vec<Endpoint>> {
    let mut table = FdTable::new(INVENTORY_BOUND);
    move |pid| match endpoints(&mut table, kind, pid) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(Vec::new()),
        result => result,
    }
}

/// A child that exited and is not reaped yet: a zombie with no FD table.
fn zombie() -> Child {
    let child = Command::new("/usr/bin/true").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut table = FdTable::new(INVENTORY_BOUND);
    while descriptors(&mut table, child.id() as i32, Kind::Socket)
        .unwrap()
        .is_some()
    {
        assert!(Instant::now() < deadline, "the child did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

#[test]
fn mac_holders_require_each_pinned_holder() {
    assert!(settle(only(&[4, 6]), &[(A, 6)], reports(&[(6, A)])).is_ok());
    assert!(settle(only(&[4, 6]), &[(A, 6)], reports(&[])).is_err());
    assert!(settle(only(&[4, 6]), &[(A, 6)], reports(&[(4, A)])).is_err());
    let pair = [(A, 4), (B, 6)];
    assert!(settle(only(&[4, 6]), &pair, reports(&[(4, A), (6, B)])).is_ok());
    let error = settle(only(&[4, 6]), &pair, reports(&[(4, A)])).unwrap_err();
    assert!(error.to_string().contains("process 6 does not hold"));
}

#[test]
fn mac_holders_refuse_two_holders_in_either_order() {
    for pids in [[4, 6], [6, 4]] {
        let error = settle(only(&pids), &[(A, 4)], reports(&[(4, A), (6, A)])).unwrap_err();
        assert!(error.to_string().contains("process 6 also holds"));
    }
}

fn extra_holder() -> io::Error {
    io::Error::other(ExtraHolder {
        pid: 6,
        index: 0,
        holder: 4,
    })
}

#[test]
fn mac_holders_pass_once_a_transient_extra_holder_leaves() {
    let mut round = 0;
    let scan = || {
        round += 1;
        let table: &[(i32, Endpoint)] = if round < 3 {
            &[(4, A), (6, A)]
        } else {
            &[(4, A)]
        };
        settle(only(&[4, 6]), &[(A, 4)], reports(table))
    };
    let mut waits = Vec::new();
    assert!(without_transient_holders(scan, |delay| waits.push(delay)).is_ok());
    assert_eq!(waits, TRANSIENT_WAITS[..2]);
}

#[test]
fn mac_holders_refuse_a_persistent_extra_holder_in_bounded_time() {
    let mut scans = 0;
    let scan = || {
        scans += 1;
        settle(only(&[4, 6]), &[(A, 4)], reports(&[(4, A), (6, A)]))
    };
    let mut waits = Vec::new();
    let error = without_transient_holders(scan, |delay| waits.push(delay)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("process 6 also holds endpoint 0 of process 4")
    );
    assert_eq!(scans, TRANSIENT_WAITS.len() + 1);
    assert_eq!(waits.iter().sum::<Duration>(), Duration::from_millis(2500));
}

#[test]
fn mac_holders_refuse_other_failures_without_a_wait() {
    let mut waits = Vec::new();
    let scan = || settle(only(&[4, 6]), &[(A, 4)], reports(&[]));
    let error = without_transient_holders(scan, |delay| waits.push(delay)).unwrap_err();
    assert!(error.to_string().contains("process 4 does not hold"));
    assert!(waits.is_empty());
    assert!(is_extra_holder(&extra_holder()));
    assert!(!is_extra_holder(&refused(
        "process 6 also holds endpoint 0 of process 4"
    )));
}

#[test]
fn mac_holders_refuse_a_failed_read_and_invalid_sizes() {
    let failed = |pid| {
        if pid == 4 {
            Ok(vec![A])
        } else {
            Err(refused("test"))
        }
    };
    assert!(settle(only(&[4, 6]), &[(A, 4)], failed).is_err());
    assert!(settle(|| Err(refused("list")), &[(A, 4)], reports(&[])).is_err());
    assert_eq!(inventory_count::<i32>(16, 16).unwrap(), None);
    assert_eq!(inventory_count::<i32>(8, 16).unwrap(), Some(2));
    assert!(inventory_count::<i32>(7, 16).is_err());
    assert!(inventory_count::<i32>(-1, 16).is_err());
    assert!(inventory_count::<i32>(20, 16).is_err());
}

#[test]
fn mac_holders_tolerate_churn_and_read_new_processes() {
    // PID 9 starts during the first round and PID 6 exits: the list changes.
    let lists = [vec![4, 6], vec![4, 9], vec![4, 9]];
    let mut calls = 0;
    let churn = || {
        calls += 1;
        Ok(lists[(calls - 1).min(2)].clone())
    };
    let mut read = Vec::new();
    let scan = settle(churn, &[(A, 4)], |pid| {
        read.push(pid);
        Ok(if pid == 4 { vec![A] } else { Vec::new() })
    });
    assert!(scan.is_ok(), "{scan:?}");
    assert_eq!(read, [4, 6, 9]);
    let mut calls = 0;
    let new_holder = move || {
        calls += 1;
        Ok(if calls == 1 { vec![4] } else { vec![4, 9] })
    };
    assert!(settle(new_holder, &[(A, 4)], |_| Ok(vec![A])).is_err());
}

#[test]
fn mac_holders_refuse_a_table_that_never_settles() {
    let mut next = 100;
    let endless = || {
        next += 1;
        Ok(vec![4, next])
    };
    let error = settle(endless, &[(A, 4)], reports(&[(4, A)])).unwrap_err();
    assert!(error.to_string().contains("did not settle"));
}

#[test]
fn mac_holders_skip_gone_processes_and_descriptors() {
    for errno in [libc::ESRCH, libc::EBADF, libc::ENOTSOCK] {
        assert!(absent::<()>(errno, String::new).unwrap().is_none());
    }
    let error = absent::<()>(libc::EPERM, || "process 7".into()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("process 7 is unreadable"));
}

#[test]
fn mac_holders_skip_a_descriptor_closed_during_the_scan() {
    // A descriptor number that no test thread can reuse: closed since the list read.
    let closed = 1_000_000;
    let error = socket_handles(own_pid(), closed).unwrap_err();
    assert!(absent::<()>(error, String::new).unwrap().is_none());
    let error = pipe_info(own_pid(), closed).unwrap_err();
    assert!(absent::<()>(error, String::new).unwrap().is_none());
    // A socket read as a pipe (a reused number of another type) is skipped too.
    let (own, _peer) = UnixStream::pair().unwrap();
    let error = pipe_info(own_pid(), own.as_raw_fd()).unwrap_err();
    assert!(
        absent::<()>(error, String::new).unwrap().is_none(),
        "errno {error}"
    );
}

#[test]
fn mac_holders_read_a_zombie_as_holding_nothing() {
    let (own, _peer) = UnixStream::pair().unwrap();
    let endpoint = socket_handles(own_pid(), own.as_raw_fd()).unwrap().unwrap();
    let mut child = zombie();
    let dead = child.id() as i32;
    assert!(!holds(Kind::Socket, dead, endpoint).unwrap());
    let scan = settle(
        only(&[dead, own_pid()]),
        &[(endpoint, own_pid())],
        user_readable(Kind::Socket),
    );
    assert!(scan.is_ok(), "{scan:?}");
    child.wait().unwrap();
    assert!(!holds(Kind::Socket, dead, endpoint).unwrap());
    // The expected process itself as a zombie still refuses.
    let mut child = zombie();
    let dead = child.id() as i32;
    assert!(
        settle(
            only(&[dead]),
            &[(endpoint, dead)],
            user_readable(Kind::Socket)
        )
        .is_err()
    );
    child.wait().unwrap();
}

#[test]
fn mac_holders_grow_for_a_large_descriptor_table() {
    let (own, _peer) = UnixStream::pair().unwrap();
    let endpoint = socket_handles(own_pid(), own.as_raw_fd()).unwrap().unwrap();
    let extra: Vec<_> = (0..64).map(|_| UnixStream::pair().unwrap()).collect();
    let mut small = FdTable::with_length(2, INVENTORY_BOUND);
    assert!(
        endpoints(&mut small, Kind::Socket, own_pid())
            .unwrap()
            .contains(&endpoint)
    );
    assert!(small.records.len() > 2 * extra.len());
    let error = endpoints(&mut FdTable::with_length(2, 4), Kind::Socket, own_pid()).unwrap_err();
    assert!(error.to_string().contains("exceeds its bound"));
}

/// Starts short-lived processes until told to stop.
fn spawn_until(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        Command::new("/usr/bin/true").status().unwrap();
    }
}

/// Replays the privileged scan over this Mac's live process table as the
/// current user while other processes start and exit, with a zombie present.
#[test]
fn mac_holders_scan_the_live_table_during_process_churn() {
    let (own, _peer) = UnixStream::pair().unwrap();
    let socket = socket_handles(own_pid(), own.as_raw_fd()).unwrap().unwrap();
    let (read, write) = std::io::pipe().unwrap();
    let (input, _) = pipe_info(own_pid(), read.as_raw_fd()).unwrap();
    let (output, flags) = pipe_info(own_pid(), write.as_raw_fd()).unwrap();
    assert_eq!((input.reverse(), flags), (output, PIPE_WRITE));
    let mut child = zombie();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| spawn_until(&stop));
        for _ in 0..10 {
            let scan = settle(
                process_ids,
                &[(socket, own_pid())],
                user_readable(Kind::Socket),
            );
            assert!(scan.is_ok(), "{scan:?}");
            let pipes = [(input, own_pid()), (output, own_pid())];
            let scan = settle(process_ids, &pipes, user_readable(Kind::Pipe));
            assert!(scan.is_ok(), "{scan:?}");
        }
        stop.store(true, Ordering::Relaxed);
    });
    child.wait().unwrap();
}
