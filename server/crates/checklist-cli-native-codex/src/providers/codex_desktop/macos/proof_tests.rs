use super::*;
use std::{
    process::{ChildStdin, Stdio},
    time::Duration,
};

#[tokio::test]
async fn codex_proof_queue_wait_leaves_the_supervisor_reactor_available() {
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take().unwrap();
    let waiting = await_queue(child, Uuid::new_v4());
    let bounded = tokio::time::timeout(Duration::from_secs(2), waiting);
    let (accepted, ()) = tokio::join!(bounded, release(input));
    assert!(accepted.unwrap());
}

async fn release(input: ChildStdin) {
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(input);
}
