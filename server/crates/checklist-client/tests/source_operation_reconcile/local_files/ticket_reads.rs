//! A ticket read that fails: a first call wrote nothing, and a retry keeps its outcome unknown.

use super::{by_path, by_selector, call, enroll};
use crate::harness::{MockReply, exchange_shared};
use checklist_client::commands::mcp::channel::Disposition;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// Send one `attachment_add` whose ticket read gets `read`; `None` closes the connection.
async fn attach(arguments: Value, read: Option<MockReply>) -> (Value, bool) {
    let budget = if matches!(read, Some(MockReply::Hold)) {
        Duration::from_millis(700)
    } else {
        Duration::from_secs(6)
    };
    let (mut machine, mut session, requests) = enroll(|_| read.into_iter().collect()).await;
    let request = call("attachment_add", arguments);
    let (reply, disposition) = exchange_shared(&mut machine, &mut session, request, budget).await;
    let requests = requests.await.unwrap();
    let reads = requests.iter().skip(2);
    for request in reads {
        assert!(request.path.contains("/tickets/T-7"), "{}", request.path);
    }
    (reply, disposition == Disposition::Revoked)
}

fn failures() -> [Option<MockReply>; 4] {
    let http = |status| Some(MockReply::Json(status, json!({})));
    [
        http("401 Unauthorized"),
        http("503 Service Unavailable"),
        None,
        Some(MockReply::Hold),
    ]
}

#[tokio::test]
async fn a_first_call_with_a_failed_ticket_read_writes_nothing() {
    let expected = [
        ("NOT_AUTHORIZED", true),
        ("CHECKLIST_UNAVAILABLE", false),
        ("CHECKLIST_UNAVAILABLE", false),
    ];
    let mut failures = failures().into_iter();
    for ((code, revoked), read) in expected.into_iter().zip(failures.by_ref()) {
        let (reply, closed) = attach(by_selector("T-7"), read).await;
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["error"]["code"], code, "{reply}");
        assert_eq!(closed, revoked, "{reply}");
        assert_eq!(data["write_outcome"], "rejected_before_execution");
        assert!(data.get("command_id").is_none(), "{reply}");
    }
    let (reply, _) = attach(by_selector("T-7"), failures.next().unwrap()).await;
    let text = reply["error"]["message"].as_str().unwrap();
    assert!(text.contains("timed out before dispatch"), "{reply}");
}

#[tokio::test]
async fn a_retry_with_a_failed_ticket_read_keeps_the_outcome_unknown() {
    let missing = Some(MockReply::Json("404 Not Found", json!({})));
    for read in failures().into_iter().chain([missing]) {
        let command = Uuid::new_v4();
        let mut arguments = by_path("T-7");
        arguments["command_id"] = json!(command);
        let (reply, _) = attach(arguments, read).await;
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN", "{reply}");
        assert_eq!(data["command_id"], json!(command));
        assert_eq!(data["write_outcome"], "unknown", "{reply}");
        assert_eq!(data["recovery"]["next_action"]["tool"], "command_status");
        let policy = &data["recovery"]["retry"]["intent_policy"];
        assert_eq!(policy, "reconcile_original_intent", "{reply}");
    }
}
