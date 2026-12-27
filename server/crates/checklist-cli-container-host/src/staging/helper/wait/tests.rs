//! Linux tests of the root side's bounded wait. They need no privilege: the test
//! process signals only its own children.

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

/// The helper's own child (as a Git child would be) ends with it at the deadline.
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
    let stdout = child.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let grandchild: libc::pid_t = line.trim().parse().unwrap();
    let start = Instant::now();
    let refused = finish(&mut child, Duration::from_millis(300)).unwrap_err();
    assert_eq!(code(&refused), "SOURCE_CAPTURE_TIMEOUT");
    assert!(start.elapsed() < Duration::from_secs(5));
    // The orphan is gone or a zombie that its new parent has not reaped yet.
    let state = (0..50).find_map(|_| {
        let stat = std::fs::read_to_string(format!("/proc/{grandchild}/stat"));
        match stat {
            Err(_) => Some('-'),
            Ok(text) if text.rsplit(") ").next().is_some_and(|s| s.starts_with('Z')) => Some('Z'),
            Ok(_) => {
                std::thread::sleep(Duration::from_millis(20));
                None
            }
        }
    });
    assert!(state.is_some(), "the group member {grandchild} still runs");
}
