use super::*;

#[cfg(unix)]
#[tokio::test]
async fn kills_the_child_at_the_deadline() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Command::new("/bin/sleep")
        .arg("10")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    assert_eq!(
        run_child(&mut child, None, Duration::from_millis(30)).await,
        Err(RunError::TimedOut)
    );
    let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.signal(), Some(9));
}

#[cfg(unix)]
#[tokio::test]
async fn oversized_stdout_fails_without_deadlock_and_exact_limit_succeeds() {
    let mut big = Command::new("/bin/sh");
    big.args([
        "-c",
        "trap '' PIPE; head -c 262144 /dev/zero | tr '\\0' 'a'",
    ]);
    let t0 = tokio::time::Instant::now();
    assert_eq!(
        bounded(&mut big, None, Duration::from_secs(5)).await,
        Err(RunError::Failed)
    );
    assert!(t0.elapsed() < Duration::from_secs(2));

    let mut exact = Command::new("/bin/sh");
    exact.args(["-c", "head -c 65536 /dev/zero | tr '\\0' 'b'"]);
    let bytes = bounded(&mut exact, None, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(bytes.len() as u64, OUTPUT_LIMIT);
    assert!(bytes.iter().all(|&b| b == b'b'));
}

#[test]
fn docker_runner_threads_configured_uid_and_container() {
    let cmd = Docker::new(2042).exec_command("custom-t3-box", &["thread", "show"], true);
    let args: Vec<_> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let pos = args.iter().position(|a| a == "--user").unwrap();
    assert_eq!(args[pos + 1], "2042");
    assert!(args.iter().any(|a| a == "--interactive") && args.iter().any(|a| a == "custom-t3-box"));
    assert!(!args.iter().any(|a| a == "1000" || a == "t3code"));
}
