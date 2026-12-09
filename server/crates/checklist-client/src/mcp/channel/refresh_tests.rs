use super::*;
use tokio::io::{AsyncWriteExt, BufReader};

#[tokio::test]
async fn cancelled_source_dispatch_allows_started_renewal_to_settle() {
    let (mut peer, broker) = tokio::io::duplex(1024);
    let (reader, mut writer) = tokio::io::split(broker);
    let mut reader = BufReader::new(reader);
    let mut io = BrokerIo::new(&mut reader, &mut writer);
    let (issued, started) = oneshot::channel();
    let (settle, response) = oneshot::channel();
    let renewal = async {
        issued.send(()).unwrap();
        response.await.unwrap();
        Ok(())
    };
    let drive = async {
        started.await.unwrap();
        write_frame(&mut peer, &cancel_request(&json!(1)))
            .await
            .unwrap();
        settle.send(()).unwrap();
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let id = json!(1);
    let (result, ()) = tokio::join!(io.before_renewal(&id, deadline, renewal), drive);
    assert!(matches!(result.unwrap(), BeforeDispatch::Cancelled));
}

#[tokio::test]
async fn terminal_refresh_closes_idle_live_binding_without_waiting_for_stdin() {
    let (_sender, receiver) = tokio::io::duplex(1024);
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    let frame = timeout(
        Duration::from_millis(100),
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer)),
    )
    .await
    .expect("idle live channel must close immediately")
    .unwrap();
    assert!(frame.is_none());
}

#[tokio::test]
async fn terminal_refresh_closes_live_binding_with_an_incomplete_frame() {
    let (mut sender, receiver) = tokio::io::duplex(1024);
    sender.write_all(b"{\"id\":1").await.unwrap();
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    assert!(
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(buffer, b"{\"id\":1");
}

#[tokio::test]
async fn terminal_refresh_preserves_queued_read_write_and_replay_replies() {
    let command = Uuid::new_v4();
    let requests = [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"message_send"}}),
        json!({"id":3,"method":"tools/call","params":{
            "name":"message_send","arguments":{"command_id":command}
        }}),
    ];
    for (index, request) in requests.into_iter().enumerate() {
        let (mut sender, receiver) = tokio::io::duplex(4096);
        sender
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut reader = BufReader::new(receiver);
        let mut buffer = Vec::new();
        let frame = refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .unwrap();
        let reply = refresh_failure(&decode_frame(&frame).unwrap());
        assert_eq!(reply["id"], request["id"]);
        let data = &reply["result"]["structuredContent"];
        match index {
            0 => assert_eq!(reply["error"]["code"], -32000),
            1 => assert_eq!(data["error"]["code"], "SESSION_REFRESH_FAILED"),
            _ => assert_eq!(
                (&data["error"]["code"], &data["command_id"]),
                (&json!("COMMAND_OUTCOME_UNKNOWN"), &json!(command))
            ),
        }
    }
}

#[tokio::test]
async fn terminal_refresh_keeps_eof_and_read_errors() {
    let (sender, receiver) = tokio::io::duplex(1024);
    drop(sender);
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    assert!(
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .is_none()
    );
    let mut reader = std::io::Cursor::new(b"too long\n");
    let error = refresh_frame(read_frame_into(&mut reader, 3, &mut buffer))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Checklist JSON frame exceeds the limit");
}
