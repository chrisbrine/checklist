use super::*;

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
