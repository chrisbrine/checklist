//! Shared request and completion checks for native asset fixtures.
use super::{AsyncBufRead, AsyncWrite, Duration, Instant, PROJECT, Value, channel, json};

pub(super) async fn terminal(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    receipt: Value,
) -> Value {
    if receipt["command_outcome"] == "accepted" {
        let operation = receipt["operation_id"]
            .as_str()
            .expect("accepted broker command has an operation ID");
        let result = call(
            read,
            write,
            id,
            "operation_wait",
            json!({
                "project_id":PROJECT, "operation_id":operation, "timeout_seconds":30,
            }),
        )
        .await;
        assert_eq!(result["command_id"], receipt["command_id"]);
        assert_eq!(result["operation_id"], operation);
        assert_eq!(result["command_outcome"], "succeeded");
        return result;
    }
    receipt
}

pub(super) async fn call(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    name: &str,
    arguments: Value,
) -> Value {
    let mut reply = exchange(read, write, id, name, arguments, || {}).await;
    assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    reply["result"]["structuredContent"].take()
}

pub(super) async fn exchange(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    name: &str,
    arguments: Value,
    after_notice: impl FnOnce(),
) -> Value {
    let id = json!(id);
    let mut frame = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    channel::stamp_deadline(&mut frame, Instant::now() + Duration::from_secs(40)).unwrap();
    channel::write_frame(write, &frame).await.unwrap();
    let mut reply = channel::read_value(read).await.unwrap();
    if let Some(command) = channel::dispatched_command(&reply, &id).unwrap() {
        after_notice();
        channel::write_frame(write, &channel::dispatch_acknowledgment(&id, command))
            .await
            .unwrap();
        reply = channel::read_value(read).await.unwrap();
    }
    reply
}
