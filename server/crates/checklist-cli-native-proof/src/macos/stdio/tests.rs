use super::*;
use crate::macos::holders::holds;
use std::os::{fd::AsRawFd, unix::net::UnixStream};

fn own_pid() -> i32 {
    std::process::id() as i32
}

#[test]
fn mac_supervisor_claude_stdio_requires_both_reciprocal_handles() {
    let (shim_in, worker_out) = UnixStream::pair().unwrap();
    let (shim_out, worker_in) = UnixStream::pair().unwrap();
    let [input, output] =
        [&shim_in, &shim_out].map(|stream| connected(own_pid(), stream.as_raw_fd(), "s").unwrap());
    let [remote_input, remote_output] = [&worker_out, &worker_in]
        .map(|stream| connected(own_pid(), stream.as_raw_fd(), "w").unwrap());
    assert_eq!(
        (input.reverse(), output.reverse()),
        (remote_input, remote_output)
    );
    let pid = own_pid();
    let holders = [
        (input, pid),
        (output, pid),
        (remote_input, pid),
        (remote_output, pid),
    ];
    assert!(holders_scan(Transport::Socket, &holders).is_ok());
    drop(worker_in);
    assert!(holders_scan(Transport::Socket, &holders).is_err());
}

#[test]
fn mac_supervisor_codex_stdio_requires_both_reciprocal_pipe_handles() {
    let (shim_in, worker_out) = std::io::pipe().unwrap();
    let (worker_in, shim_out) = std::io::pipe().unwrap();
    let [
        (input, read),
        (output, write),
        (remote_input, _),
        (remote_output, _),
    ] = [
        &shim_in.as_raw_fd(),
        &shim_out.as_raw_fd(),
        &worker_out.as_raw_fd(),
        &worker_in.as_raw_fd(),
    ]
    .map(|fd| pipe_info(own_pid(), *fd).unwrap());
    assert_eq!((read, write), (PIPE_READ, PIPE_WRITE));
    assert_eq!(
        (input.reverse(), output.reverse()),
        (remote_input, remote_output)
    );
    let pid = own_pid();
    let holders = [
        (input, pid),
        (output, pid),
        (remote_input, pid),
        (remote_output, pid),
    ];
    assert!(holders_scan(Transport::Pipe, &holders).is_ok());
    drop(worker_in);
    assert!(holders_scan(Transport::Pipe, &holders).is_err());
}

#[test]
fn mac_supervisor_stdio_refusal_names_the_failed_step() {
    let error = Stdio::observe(1, 2, Transport::Socket).err().unwrap();
    assert!(error.to_string().contains("not distinct user processes"));
    // The test runner's stdio decides which later step refuses; each one is named.
    let shim = std::process::id();
    let error = Stdio::observe(shim, shim + 1, Transport::Socket)
        .err()
        .unwrap();
    let named = [
        "the shim stdin",
        "the shim stdout",
        "share a connection",
        "the holder scan",
    ];
    let text = error.to_string();
    assert!(text.starts_with("shim stdio refused: "), "{text}");
    assert!(named.iter().any(|step| text.contains(step)), "{text}");
}

/// Each endpoint is held by its paired process now. The whole-system scan
/// needs root; checklist-cli-host tests it over the live table as this user.
fn holders_scan(kind: Transport, holders: &[(Endpoint, i32)]) -> Result<(), ()> {
    let held = |(endpoint, pid): &(Endpoint, i32)| holds(kind, *pid, *endpoint).unwrap();
    holders.iter().all(held).then_some(()).ok_or(())
}
