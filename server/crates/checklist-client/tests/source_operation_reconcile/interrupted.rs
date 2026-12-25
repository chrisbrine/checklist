//! CL-886: the way on after a job that the service ended, with the same arguments and with others.

use super::harness::{MockReply, admit_reply, start_mock};
use checklist_client::commands::mcp::Mcp;
use checklist_client_session::{Server, Session};
use reqwest::{Url, header::HeaderValue};
use serde_json::{Value, json};
use uuid::Uuid;

const TOOL: &str = "media_intake_preview";

fn call(text: &str, command: Option<Uuid>) -> Value {
    let mut arguments = json!({"project_id":"project","round_id":"round","text":text});
    if let Some(command) = command {
        arguments["command_id"] = json!(command);
    }
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":TOOL,"arguments":arguments}})
}

fn accepted(command: Uuid) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
        "command_id":command,"command_outcome":"accepted"}}})
}

fn ended(content: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"isError":true,"structuredContent":content}})
}

fn data(reply: &Value) -> &Value {
    &reply["result"]["structuredContent"]
}

/// A helper in front of a service that lists the tool and then gives `replies`.
async fn helper(replies: Vec<MockReply>) -> Mcp {
    let catalog = json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{"tools":[
        {"name":TOOL,"annotations":{"readOnlyHint":false},"inputSchema":{"properties":{}}}
    ]}});
    let (origin, _requests) = start_mock(|_| {
        std::iter::once(MockReply::Json("200 OK", catalog))
            .chain(replies)
            .collect()
    })
    .await;
    let server = Server::loopback_fixture(Url::parse(&origin).unwrap()).unwrap();
    Mcp::new(Session::fixture(
        server,
        HeaderValue::from_static("Bearer fixture"),
    ))
}

/// The first job ends with `ending`. A new call with other arguments goes out at once. One with the
/// same arguments first names the open command. A replay with that ID reads the ending as `code`
/// and `outcome`, and then the same arguments go out again.
async fn both_ways_on(ending: impl Fn(Uuid) -> Value, code: &str, outcome: &str) {
    let [first, other, again] = [(); 3].map(|()| Uuid::new_v4());
    let answer = |command| MockReply::Json("200 OK", accepted(command));
    let mut mcp = helper(vec![
        admit_reply(first),
        answer(first),
        admit_reply(other),
        answer(other),
        MockReply::Json("200 OK", ended(ending(first))),
        admit_reply(again),
        answer(again),
    ])
    .await;
    assert_eq!(mcp.exchange(call("a", None)).await, accepted(first));
    assert_eq!(mcp.exchange(call("b", None)).await, accepted(other));
    let open = mcp.exchange(call("a", None)).await;
    assert_eq!(data(&open)["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    assert_eq!(data(&open)["command_id"], json!(first));
    let read = mcp.exchange(call("a", Some(first))).await;
    assert_eq!(data(&read)["error"]["code"], code);
    assert_eq!(data(&read)["command_outcome"], outcome);
    assert_eq!(mcp.exchange(call("a", None)).await, accepted(again));
}

fn interrupted(command: Uuid, recoverable: bool) -> Value {
    json!({"command_id":command,"command_outcome":"unknown",
        "error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":recoverable}}})
}

#[tokio::test]
async fn a_refused_job_leaves_both_ways_open() {
    let refused = |command| {
        json!({"command_id":command,"command_outcome":"rejected",
            "error":{"code":"MEDIA_CONTEXT_CHANGED","details":{}}})
    };
    both_ways_on(refused, "MEDIA_CONTEXT_CHANGED", "rejected").await;
}

/// The service says that no replay can settle this command. Keeping it open would block its
/// arguments until the helper ends.
#[tokio::test]
async fn an_unknown_outcome_that_no_replay_can_settle_leaves_both_ways_open() {
    let ending = |command| interrupted(command, false);
    both_ways_on(ending, "OPERATION_INTERRUPTED", "unknown").await;
}

/// A purge retires a command that names what it removes. Its receipt never comes back.
#[tokio::test]
async fn an_expired_receipt_leaves_both_ways_open() {
    let expired = |_| json!({"error":{"code":"COMMAND_RESULT_EXPIRED","details":{}}});
    both_ways_on(expired, "COMMAND_OUTCOME_UNKNOWN", "unknown").await;
}

/// A replay with the original ID runs this one again, so it stays open for that.
#[tokio::test]
async fn a_recoverable_job_stays_open_for_its_replay() {
    let command = Uuid::new_v4();
    let mut mcp = helper(vec![
        admit_reply(command),
        MockReply::Json("200 OK", ended(interrupted(command, true))),
        MockReply::Json("200 OK", accepted(command)),
    ])
    .await;
    let first = mcp.exchange(call("a", None)).await;
    assert_eq!(data(&first)["error"]["code"], "OPERATION_INTERRUPTED");
    let replay = mcp.exchange(call("a", Some(command))).await;
    assert_eq!(replay, accepted(command));
}
