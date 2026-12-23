//! CL-742: a container channel that lost its broker exchange connects again before the
//! next call and keeps its stdio policy (the raw `_meta.threadId` check of a shared
//! channel and the attachment budget), so a reconnect never loosens a check or shortens
//! a call. CL-791: a connection that the broker closed behind its reply is replaced before
//! the next call.

use super::*;
use checklist_client::commands::mcp::channel::broker_deadline;
use tokio::sync::mpsc::UnboundedReceiver;

type Replies = Lines<BufReader<DuplexStream>>;

/// Admit the first broker connection and take call 1 without answering it.
async fn hold_first_call(
    backs: &mut UnboundedReceiver<UnixStream>,
) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let (mut first, writer) = admitted(backs.recv().await.unwrap()).await;
    assert_eq!(read_value(&mut first).await.unwrap()["id"], 1);
    (first, writer)
}

/// Send call 1 and read the reply of its lost exchange.
async fn lose_first_call(stdin: &mut DuplexStream, replies: &mut Replies) {
    let call = line(1, "tools/call");
    stdin.write_all(call.as_bytes()).await.unwrap();
    let lost = next(replies).await;
    assert!(lost.to_string().contains("CHECKLIST_UNAVAILABLE"), "{lost}");
}

/// Read the catalog notice that follows the first call on a new connection, close stdin
/// and see the shim end.
async fn end_after_notice(stdin: DuplexStream, mut replies: Replies) {
    let notice = next(&mut replies).await;
    assert_eq!(notice["method"], "notifications/tools/list_changed");
    drop(stdin);
    assert!(replies.next_line().await.unwrap().is_none());
}

/// Serve `client` and `brokers` on a container channel with a 2 s tool timeout.
async fn serve_with(
    connect: Connect,
    (input, output): (DuplexStream, DuplexStream),
    client: impl Future<Output = ()>,
    brokers: impl Future<Output = ()>,
) {
    let shim = run_on(connect, (2, to_stderr()), input, output);
    let (served, (), ()) = tokio::join!(shim, client, brokers);
    served.unwrap();
}

/// `DUPLICATE_THREAD` with call ID `id`, as one stdio line.
fn duplicate_thread(id: u64) -> Vec<u8> {
    let frame = DUPLICATE_THREAD.replace(r#""id":1"#, &format!(r#""id":{id}"#));
    format!("{frame}\n").into_bytes()
}

/// After a lost broker exchange the front end answers that call with
/// `CHECKLIST_UNAVAILABLE`, serves the next call on a new broker connection and asks the
/// client to list the tools again. Before CL-742 every later call got `BROKER_REQUIRED`.
#[tokio::test]
async fn container_channel_connects_again_after_a_lost_broker_exchange() {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let ((mut stdin, input), (output, stdout)) = (duplex(4096), duplex(64 * 1024));
    let brokers = async move {
        let (mut first, _writer) = hold_first_call(&mut backs).await;
        fake_broker(backs.recv().await.unwrap(), &[(false, false)]).await;
        let closed = read_value(&mut first).await;
        assert!(closed.is_err(), "the lost pair is closed");
    };
    let client = async move {
        let mut replies = BufReader::new(stdout).lines();
        lose_first_call(&mut stdin, &mut replies).await;
        stdin
            .write_all(line(2, "tools/call").as_bytes())
            .await
            .unwrap();
        let served = next(&mut replies).await;
        assert_eq!(
            (&served["id"], &served["result"]["isError"]),
            (&json!(2), &json!(false))
        );
        end_after_notice(stdin, replies).await;
    };
    serve_with(connect, (input, output), client, brokers).await;
}

/// Review finding B1: after a lost exchange on a shared channel, a frame with a duplicate
/// `_meta.threadId` is refused (-32700) while the channel waits for its reconnect, and
/// also when it is pipelined behind the call that reconnects. Before the fix the lost
/// channel dropped the check, and the frame reached the new broker connection.
#[tokio::test]
async fn a_shared_channel_keeps_the_thread_check_across_a_reconnect() {
    let (connect, mut backs) = socket_pairs(ORIGIN, true);
    let ((mut stdin, input), (output, stdout)) = (duplex(4096), duplex(64 * 1024));
    let brokers = async move {
        let _held = hold_first_call(&mut backs).await;
        fake_broker(backs.recv().await.unwrap(), &[(false, false)]).await;
    };
    let client = async move {
        let mut replies = BufReader::new(stdout).lines();
        lose_first_call(&mut stdin, &mut replies).await;
        stdin.write_all(&duplicate_thread(9)).await.unwrap();
        assert_eq!(
            next(&mut replies).await["error"]["code"],
            -32700,
            "while waiting"
        );
        let mut pipelined = line(2, "tools/call").into_bytes();
        pipelined.extend(duplicate_thread(10));
        stdin.write_all(&pipelined).await.unwrap();
        assert_eq!(next(&mut replies).await["id"], 2);
        let notice = next(&mut replies).await;
        assert_eq!(notice["method"], "notifications/tools/list_changed");
        assert_eq!(
            next(&mut replies).await["error"]["code"],
            -32700,
            "pipelined"
        );
        drop(stdin);
        assert!(replies.next_line().await.unwrap().is_none());
    };
    serve_with(connect, (input, output), client, brokers).await;
}

/// Review finding B2: an `attachment_read` call that reconnects after a lost exchange
/// keeps the attachment budget. Before the fix the missing channel made it a plain call
/// with the 2 s tool timeout.
#[tokio::test]
async fn an_attachment_call_keeps_its_budget_across_a_reconnect() {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let ((mut stdin, input), (output, stdout)) = (duplex(4096), duplex(64 * 1024));
    let brokers = async move {
        let _held = hold_first_call(&mut backs).await;
        let (mut second, mut writer) = admitted(backs.recv().await.unwrap()).await;
        let call = read_value(&mut second).await.unwrap();
        let deadline = broker_deadline(&call).expect("a stamped deadline");
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(left > Duration::from_secs(600), "{left:?}");
        let result = json!({"content":[],"isError":false});
        let reply = json!({"jsonrpc":"2.0","id":call["id"],"result":result});
        write_frame(&mut writer, &reply).await.unwrap();
    };
    let client = async move {
        let mut replies = BufReader::new(stdout).lines();
        lose_first_call(&mut stdin, &mut replies).await;
        let arguments = json!({"representation":"original"});
        let params = json!({"name":"attachment_read","arguments":arguments});
        let read = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params});
        stdin
            .write_all(format!("{read}\n").as_bytes())
            .await
            .unwrap();
        assert_eq!(next(&mut replies).await["id"], 2);
        end_after_notice(stdin, replies).await;
    };
    serve_with(connect, (input, output), client, brokers).await;
}

/// Send call `id`, see it served, and read the catalog notice that follows it.
async fn served_with_notice(stdin: &mut DuplexStream, replies: &mut Replies, id: u64) {
    let call = line(id, "tools/call");
    stdin.write_all(call.as_bytes()).await.unwrap();
    let served = next(replies).await;
    let expected = (&json!(id), &json!(false));
    assert_eq!(
        (&served["id"], &served["result"]["isError"]),
        expected,
        "{served}"
    );
    let notice = next(replies).await;
    assert_eq!(notice["method"], "notifications/tools/list_changed");
}

/// CL-791 (CL-742 review advice A2): a broker that ends its connection right after a reply
/// without a refusal (as after a late dispatch acknowledgment) closed its end before the
/// reply reached the shim, so the next call goes to a new connection at once. Before the
/// fix that call met the closed pair and failed with `CHECKLIST_UNAVAILABLE` first.
#[tokio::test]
async fn a_call_after_the_broker_closed_behind_its_reply_reaches_a_new_connection() {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let ((mut stdin, input), (output, stdout)) = (duplex(4096), duplex(64 * 1024));
    let brokers = async move {
        fake_broker(backs.recv().await.unwrap(), &[(false, false)]).await;
        fake_broker(backs.recv().await.unwrap(), &[(false, false)]).await;
    };
    let client = async move {
        let mut replies = BufReader::new(stdout).lines();
        served_with_notice(&mut stdin, &mut replies, 1).await;
        served_with_notice(&mut stdin, &mut replies, 2).await;
        drop(stdin);
        assert!(replies.next_line().await.unwrap().is_none());
    };
    serve_with(connect, (input, output), client, brokers).await;
}
