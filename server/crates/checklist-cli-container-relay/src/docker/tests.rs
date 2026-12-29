use super::*;

#[test]
fn container_id_comes_only_from_a_docker_scope_with_a_full_id() {
    let id = "a".repeat(64);
    assert_eq!(
        docker_id(&format!("/system.slice/docker-{id}.scope")),
        Some(id.as_str())
    );
    assert_eq!(docker_id(&format!("/user.slice/docker-{id}.scope")), None);
    assert_eq!(docker_id("/system.slice/docker-abc.scope"), None);
    assert_eq!(
        parse_inspect(&format!("/agent-claude-1 {id} 4242 true")),
        Some(("agent-claude-1".to_owned(), id.clone(), 4242))
    );
    assert_eq!(
        parse_inspect(&format!("/agent-claude-1 {id} 0 false")),
        None
    );
    assert_eq!(
        parse_inspect(&format!("agent-claude-1 {id} 4242 true")),
        None
    );
}

#[cfg(unix)]
#[test]
fn drains_large_stdout_above_64k_pipe_buffer_without_deadlock() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "head -c 262144 /dev/zero | tr '\\0' 'x'; echo warn >&2",
    ]);
    let started = Instant::now();
    let out = run_bounded(&mut cmd, Duration::from_secs(3), 512 * 1024, false).unwrap();
    assert_eq!(out.len(), 262_144);
    assert!(out.iter().all(|&b| b == b'x'));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[cfg(unix)]
#[test]
fn rejects_oversized_nonzero_and_slow_commands_and_handles_partial_missing() {
    let mut big = Command::new("/bin/sh");
    big.args(["-c", "head -c 262144 /dev/zero | tr '\\0' 'y'"]);
    let err = run_bounded(&mut big, Duration::from_secs(3), 64 * 1024, false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let mut failed = Command::new("/bin/sh");
    failed.args(["-c", "echo partial; echo 'daemon unreachable' >&2; exit 1"]);
    assert!(run_bounded(&mut failed, Duration::from_secs(2), 4096, false).is_err());
    assert!(run_bounded(&mut failed, Duration::from_secs(2), 4096, true).is_err());
    let mut miss = Command::new("/bin/sh");
    miss.args([
        "-c",
        "echo '/live 1 2 true'; echo 'Error: No such container: x' >&2; exit 1",
    ]);
    assert!(run_bounded(&mut miss, Duration::from_secs(2), 4096, false).is_err());
    assert_eq!(
        run_bounded(&mut miss, Duration::from_secs(2), 4096, true).unwrap(),
        b"/live 1 2 true\n"
    );
    let mut slow = Command::new("/bin/sleep");
    slow.arg("10");
    let t0 = Instant::now();
    let err = run_bounded(&mut slow, Duration::from_millis(80), 4096, false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(t0.elapsed() < Duration::from_secs(2));
}
