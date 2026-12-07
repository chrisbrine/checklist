use super::*;
use std::{
    process::{Child, Command},
    time::{Duration, Instant},
};

fn only(pids: &[i32]) -> impl FnMut() -> io::Result<Vec<i32>> + '_ {
    move || Ok(pids.to_vec())
}

/// The handles that the holder of `peer` has, seen from this process.
fn endpoint_of(peer: &UnixStream) -> Handles {
    own_handles(std::process::id() as i32, peer.as_raw_fd()).unwrap()
}

/// A child that exited and is not reaped yet: a zombie with no FD table.
fn zombie() -> Child {
    let child = Command::new("/usr/bin/true").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while sockets(&mut FdTable::new(INVENTORY_BOUND), child.id() as i32)
        .unwrap()
        .is_some()
    {
        assert!(Instant::now() < deadline, "the child did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

#[test]
fn mac_supervisor_inventory_requires_the_pinned_holder() {
    assert!(require_settled_only_holder(only(&[4, 6]), 6, |pid| Ok(pid == 6)).is_ok());
    assert!(require_settled_only_holder(only(&[4, 6]), 6, |_| Ok(false)).is_err());
    assert!(require_settled_only_holder(only(&[4, 6]), 6, |pid| Ok(pid == 4)).is_err());
}

#[test]
fn mac_supervisor_inventory_refuses_two_holders_in_either_order() {
    // Model the same endpoint in two tables while the original peer remains live.
    for pids in [[4, 6], [6, 4]] {
        assert!(require_settled_only_holder(only(&pids), 4, |_| Ok(true)).is_err());
    }
}

#[test]
fn mac_supervisor_inventory_refuses_a_failed_read() {
    let failed = |pid| {
        if pid == 4 {
            Ok(true)
        } else {
            Err(refused("test"))
        }
    };
    assert!(require_settled_only_holder(only(&[4, 6]), 4, failed).is_err());
    assert_eq!(inventory_count::<i32>(16, 16).unwrap(), None);
    assert_eq!(inventory_count::<i32>(8, 16).unwrap(), Some(2));
    assert!(inventory_count::<i32>(7, 16).is_err());
    assert!(inventory_count::<i32>(-1, 16).is_err());
    assert!(inventory_count::<i32>(20, 16).is_err());
}

#[test]
fn mac_supervisor_inventory_tolerates_churn_and_reads_new_processes() {
    // PID 9 starts during the first round and PID 6 exits: the list changes.
    let lists = [vec![4, 6], vec![4, 9], vec![4, 9]];
    let mut calls = 0;
    let mut churn = || {
        calls += 1;
        Ok(lists[(calls - 1).min(2)].clone())
    };
    let mut read = Vec::new();
    assert!(
        require_settled_only_holder(&mut churn, 4, |pid| {
            read.push(pid);
            Ok(pid == 4)
        })
        .is_ok()
    );
    assert_eq!(read, [4, 6, 9]);
    let mut calls = 0;
    let new_holder = move || {
        calls += 1;
        Ok(if calls == 1 { vec![4] } else { vec![4, 9] })
    };
    assert!(require_settled_only_holder(new_holder, 4, |_| Ok(true)).is_err());
}

#[test]
fn mac_supervisor_inventory_refuses_a_table_that_never_settles() {
    let mut next = 100;
    let endless = || {
        next += 1;
        Ok(vec![4, next])
    };
    let error = require_settled_only_holder(endless, 4, |pid| Ok(pid == 4)).unwrap_err();
    assert!(error.to_string().contains("did not settle"));
}

#[test]
fn mac_supervisor_inventory_skips_gone_processes_and_descriptors() {
    for errno in [libc::ESRCH, libc::EBADF, libc::ENOTSOCK] {
        assert!(absent::<()>(errno, String::new).unwrap().is_none());
    }
    let error = absent::<()>(libc::EPERM, || "process 7".into()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("process 7 is unreadable"));
}

#[tokio::test]
async fn mac_supervisor_inventory_reads_a_zombie_as_holding_nothing() {
    let (_own, peer) = UnixStream::pair().unwrap();
    let endpoint = endpoint_of(&peer);
    let own_pid = std::process::id() as i32;
    let mut child = zombie();
    let dead = child.id() as i32;
    let mut table = FdTable::new(INVENTORY_BOUND);
    assert!(!holds(dead, endpoint, &mut table).unwrap());
    let scan = require_settled_only_holder(only(&[dead, own_pid]), own_pid, |pid| {
        holds(pid, endpoint, &mut table)
    });
    assert!(scan.is_ok(), "{scan:?}");
    child.wait().unwrap();
    assert!(!holds(dead, endpoint, &mut table).unwrap());
}

#[tokio::test]
async fn mac_supervisor_inventory_grows_for_a_large_descriptor_table() {
    let (_own, peer) = UnixStream::pair().unwrap();
    let endpoint = endpoint_of(&peer);
    let own_pid = std::process::id() as i32;
    let extra: Vec<_> = (0..64).map(|_| UnixStream::pair().unwrap()).collect();
    let mut small = FdTable::with_length(2, INVENTORY_BOUND);
    assert!(holds(own_pid, endpoint, &mut small).unwrap());
    assert!(small.records.len() > 2 * extra.len());
    let error = holds(own_pid, endpoint, &mut FdTable::with_length(2, 4)).unwrap_err();
    assert!(error.to_string().contains("exceeds its bound"));
}

/// Another account's table is unreadable without root: count it as not holding.
fn user_readable_holds(pid: i32, endpoint: Handles, table: &mut FdTable) -> io::Result<bool> {
    match holds(pid, endpoint, table) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(false),
        result => result,
    }
}

/// Replays the privileged scan over this Mac's live process table as the
/// current user. Other accounts' tables are unreadable without root.
#[tokio::test]
async fn mac_supervisor_inventory_scans_the_live_process_table() {
    let (_own, peer) = UnixStream::pair().unwrap();
    let endpoint = endpoint_of(&peer);
    let own_pid = std::process::id() as i32;
    let mut child = zombie();
    let mut table = FdTable::new(INVENTORY_BOUND);
    let mut read = |pid| user_readable_holds(pid, endpoint, &mut table);
    for _ in 0..20 {
        let scan = require_settled_only_holder(process_ids, own_pid, &mut read);
        assert!(scan.is_ok(), "{scan:?}");
    }
    child.wait().unwrap();
}

#[tokio::test]
async fn mac_supervisor_kernel_requires_reciprocal_socket_holder() {
    let pid = std::process::id() as i32;
    let (a, b) = UnixStream::pair().unwrap();
    assert!(check_holder(&a, pid).is_ok());
    assert!(check_holder(&a, 0).is_err());
    drop(b);
    assert!(check_holder(&a, pid).is_err());
}
