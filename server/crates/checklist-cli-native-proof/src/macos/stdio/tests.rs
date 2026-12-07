use super::*;
use std::os::{fd::AsRawFd, unix::net::UnixStream};

#[test]
fn mac_supervisor_claude_stdio_requires_both_reciprocal_handles() {
    let pid = std::process::id() as i32;
    let (shim_in, worker_out) = UnixStream::pair().unwrap();
    let (shim_out, worker_in) = UnixStream::pair().unwrap();
    let endpoints = [&shim_in, &shim_out, &worker_out, &worker_in]
        .map(|stream| socket(pid, stream.as_raw_fd()).unwrap().unwrap());
    let mut inventory = vec![MaybeUninit::uninit(); FD_LIMIT];
    let mut check = || {
        require_holders(&[pid], &endpoints, &[pid; 4], |pid, inspect| {
            scan_endpoints(pid, &mut inventory, Transport::Socket, inspect)
        })
    };
    assert!(check().is_some());
    drop(worker_in);
    assert!(check().is_none());
}

#[test]
fn mac_supervisor_codex_stdio_requires_both_reciprocal_pipe_handles() {
    let pid = std::process::id() as i32;
    let (shim_in, worker_out) = std::io::pipe().unwrap();
    let (worker_in, shim_out) = std::io::pipe().unwrap();
    let fds = [
        shim_in.as_raw_fd(),
        shim_out.as_raw_fd(),
        worker_out.as_raw_fd(),
        worker_in.as_raw_fd(),
    ];
    let [
        (input, read),
        (output, write),
        (remote_input, _),
        (remote_output, _),
    ] = fds.map(|fd| pipe(pid, fd).unwrap());
    assert_eq!((read, write), (PIPE_READ, PIPE_WRITE));
    assert!(remote_input == Endpoint(input.1, input.0));
    assert!(remote_output == Endpoint(output.1, output.0));
    let endpoints = [input, output, remote_input, remote_output];
    let mut inventory = vec![MaybeUninit::uninit(); FD_LIMIT];
    let mut check = || {
        require_holders(&[pid], &endpoints, &[pid; 4], |pid, inspect| {
            scan_endpoints(pid, &mut inventory, Transport::Pipe, inspect)
        })
    };
    assert!(check().is_some());
    drop(worker_in);
    assert!(check().is_none());
}

#[test]
fn mac_supervisor_claude_stdio_refuses_wrong_or_second_worker_and_incomplete_scan() {
    let endpoints = [
        Endpoint(10, 20),
        Endpoint(11, 21),
        Endpoint(20, 10),
        Endpoint(21, 11),
    ];
    let expected = [41, 41, 40, 40];
    let check = |extra: Option<i32>, unavailable, worker| {
        let reported = [
            (41, &endpoints[..2]),
            (worker, &endpoints[2..]),
            (extra.unwrap_or(0), &endpoints[2..]),
        ];
        require_holders(&[40, 41, 42], &endpoints, &expected, |pid, inspect| {
            (Some(pid) != unavailable).then_some(())?;
            reported
                .iter()
                .filter(|(holder, _)| *holder == pid)
                .flat_map(|(_, endpoints)| endpoints.iter().copied())
                .try_for_each(inspect)
        })
    };
    assert!(check(None, None, 40).is_some());
    assert!(check(None, None, 42).is_none());
    assert!(check(Some(42), None, 40).is_none());
    assert!(check(None, Some(42), 40).is_none());
}
