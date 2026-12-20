use super::*;
use tokio::io::{AsyncBufReadExt, BufReader, duplex};

fn long_reply() -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"content":"x".repeat(64)}})
}

/// CL-742: a client that reads nothing ends the write once the budget from the ready reply
/// passes, even when the request deadline passed long before, and not earlier.
#[tokio::test]
async fn a_client_that_reads_nothing_ends_the_write_after_the_budget() {
    let (mut output, _client) = duplex(8);
    let budget = Duration::from_millis(300);
    let start = Instant::now();
    let expired = start - Duration::from_secs(1);
    let reply = long_reply();
    let written = write_within((expired, budget), &mut output, Some(&reply), true).await;
    let error = written.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() >= budget, "{:?}", start.elapsed());
    assert!(start.elapsed() < budget + Duration::from_secs(2));
}

/// A reply that is ready early in a long request window may still use the rest of it.
#[tokio::test]
async fn a_reply_may_use_the_rest_of_a_longer_request_window() {
    let (mut output, client) = duplex(8);
    let window = (
        Instant::now() + Duration::from_millis(900),
        Duration::from_millis(100),
    );
    let reply = long_reply();
    let read = async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut lines = BufReader::new(client).lines();
        lines.next_line().await.unwrap().unwrap()
    };
    let write = write_within(window, &mut output, Some(&reply), false);
    let (written, line) = tokio::join!(write, read);
    written.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), reply);
}
