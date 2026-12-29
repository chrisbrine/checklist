//! Linux tests of the root side's bounded wait (signals only test-owned children).

use super::*;
use crate::staging::helper::code;
use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Instant,
};

#[test]
fn root_waits_a_bounded_time_and_reaps_a_helper_that_does_not_end() {
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let refused = finish(&mut child, Duration::from_millis(200)).unwrap_err();
    assert_eq!(code(&refused), "SOURCE_CAPTURE_TIMEOUT");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(child.try_wait().unwrap().is_some(), "the helper is reaped");
    let mut quick = Command::new("true").spawn().unwrap();
    assert!(
        finish(&mut quick, Duration::from_secs(5))
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn a_lingering_helper_keeps_its_slot_until_exit() {
    let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let sender = child.stdin.take().unwrap();
    let capacity = Arc::new(tokio::sync::Semaphore::new(1));
    let reservation = Arc::clone(&capacity).try_acquire_owned().unwrap();
    retain_until_exit(child, reservation);
    assert!(capacity.try_acquire().is_err());
    drop(sender);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), capacity.acquire())
            .await
            .is_ok()
    );
}

#[test]
fn the_deadline_kills_the_whole_process_group() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 60 & echo $!; exec sleep 60"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let grandchild: libc::pid_t = line.trim().parse().unwrap();
    let start = Instant::now();
    let refused = finish(&mut child, Duration::from_millis(300)).unwrap_err();
    assert_eq!(code(&refused), "SOURCE_CAPTURE_TIMEOUT");
    assert!(start.elapsed() < Duration::from_secs(5));
    let state =
        (0..50).find_map(
            |_| match std::fs::read_to_string(format!("/proc/{grandchild}/stat")) {
                Err(_) => Some('-'),
                Ok(text) if text.rsplit(") ").next().is_some_and(|s| s.starts_with('Z')) => {
                    Some('Z')
                }
                Ok(_) => {
                    std::thread::sleep(Duration::from_millis(20));
                    None
                }
            },
        );
    assert!(state.is_some(), "the group member {grandchild} still runs");
}

fn eintr_twice_then_ok(attempts: &mut usize) -> io::Result<ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    *attempts += 1;
    let err = || io::Error::from_raw_os_error(libc::EINTR);
    (*attempts >= 3)
        .then(|| ExitStatus::from_raw(0))
        .ok_or_else(err)
}

#[tokio::test]
async fn reap_retries_eintr_without_leaking_semaphore_permit() {
    let cap = Arc::new(tokio::sync::Semaphore::new(2));
    let acq = || Arc::clone(&cap).try_acquire_owned().unwrap();
    let mut attempts = 0usize;
    reap_with(|| eintr_twice_then_ok(&mut attempts), acq());
    assert_eq!((attempts, cap.available_permits()), (3, 2));
    reap_with(|| Err(io::Error::from_raw_os_error(libc::ECHILD)), acq());
    assert_eq!(cap.available_permits(), 2);
    reap_with(|| Err(io::Error::from_raw_os_error(libc::EACCES)), acq());
    assert_eq!(cap.available_permits(), 1);
}
