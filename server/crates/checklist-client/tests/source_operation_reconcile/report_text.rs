//! End-to-end `SharedEnrollment` regressions for sourceless `report_text` uploads,
//! file-backed `FILE_ACCESS_REQUIRED` refusals, and interrupted-operation recovery (CL-903).

use crate::harness::{
    FixtureIds, MockReply, admit_reply, call_shared, start_mock, test_binding, test_machine,
};
use checklist_client::commands::{Digest, Machine, mcp::channel::SharedEnrollment};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const TICKET: &str = "00000000-0000-0000-0000-000000000007";

async fn enroll_sourceless(origin: &str, ids: &FixtureIds) -> (Machine, SharedEnrollment) {
    let machine = test_machine(origin, ids);
    let mut binding = test_binding();
    binding.capabilities.extend(["attachment_add", "project_icon_import"].map(String::from));
    let mut verify = async |_| Ok(None);
    let session = SharedEnrollment::enroll(&machine, &binding, &mut verify, None)
        .await
        .unwrap();
    (machine, session)
}

fn report_call(text: &str, sha: &str, command_id: Option<Uuid>) -> Value {
    let mut args = json!({
        "project_id": "project", "task_id": TICKET, "name": "report.txt",
        "description": "Independent check", "mode": "managed",
        "source": {"kind": "report_text", "text": text}, "expected_sha256": sha,
    });
    if let Some(cmd) = command_id {
        args["command_id"] = json!(cmd);
    }
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "attachment_add", "arguments": args}})
}

fn att_catalog() -> MockReply {
    let tool = json!({"name": "attachment_add", "inputSchema": {"type": "object", "properties": {}}});
    MockReply::Json("200 OK", json!({"jsonrpc": "2.0", "id": "checklist-catalog", "result": {"tools": [tool]}}))
}

#[tokio::test]
async fn sourceless_report_text_reserves_upload_while_file_backed_assets_refuse() {
    let text = "Independent check passed.\n";
    let digest = Digest::hash(text.as_bytes());
    let (ids, reserve_cmd) = (FixtureIds::new(), Uuid::new_v4());
    let receipt = json!({"command_id": reserve_cmd, "error": {"code": "RECEIPT_UNAVAILABLE", "details": {}}});
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 1)
            .into_iter()
            .chain([admit_reply(reserve_cmd), MockReply::Json("409 Conflict", receipt)])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_sourceless(&origin, &ids).await;
    let reply = call_shared(&mut machine, &mut session, report_call(text, &digest.to_string(), None), Duration::from_secs(5)).await;
    assert_eq!(reply["result"]["structuredContent"]["error"]["code"], "RECEIPT_UNAVAILABLE", "{reply}");
    let wrong_sha = Digest::hash(b"wrong").to_string();
    let bad = call_shared(&mut machine, &mut session, report_call(text, &wrong_sha, None), Duration::from_secs(5)).await;
    assert_eq!(bad["result"]["structuredContent"]["error"]["code"], "SOURCE_CHANGED", "{bad}");
    for (name, args) in [
        ("attachment_add", json!({"project_id":"project","task_id":TICKET,"path":"review.patch"})),
        ("attachment_add", json!({"project_id":"project","task_id":TICKET,"source":{"kind":"workspace_file","path":"review.patch"}})),
        ("attachment_add", json!({"project_id":"project","task_id":TICKET,"source":{"kind":"attempt_evidence","task_id":TICKET,"attempt_id":"claim","path":"out.txt"}})),
        ("attachment_add", json!({"project_id":"project","task_id":TICKET,"mode":"external_reference","path":"big.bin"})),
        ("project_icon_import", json!({"project_id":"project","path":"icon.png"})),
    ] {
        let req = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": args}});
        let refused = call_shared(&mut machine, &mut session, req, Duration::from_secs(5)).await;
        assert_eq!(refused["result"]["structuredContent"]["error"]["code"], "FILE_ACCESS_REQUIRED", "{name} {args}");
    }
    let reqs = reqs.await.unwrap();
    let reserve = reqs.iter().find(|r| r.path == "/v1/projects/project/uploads").expect("upload reserve");
    assert_eq!(reserve.body["name"], "report.txt");
    assert_eq!(reserve.body["size"], text.len());
    assert_eq!(reserve.body["sha256"], json!(digest));
    assert_eq!(reserve.body["task_id"], TICKET);
}

#[tokio::test]
async fn sourceless_report_text_resumes_interrupted_operation_without_reupload() {
    let text = "Recovered report text\n";
    let (ids, cmd, upload, sha) = (FixtureIds::new(), Uuid::new_v4(), Uuid::new_v4(), Digest::hash(text.as_bytes()).to_string());
    let interrupted = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": true, "content": [{"type": "text", "text": "{}"}], "structuredContent": {
        "command_id": cmd, "command_outcome": "rejected",
        "error": {"code": "OPERATION_INTERRUPTED", "details": {"recoverable": true}},
        "attachment_recovery": {"resume_stage": "unstarted", "resumable": true, "staged_upload": upload, "task_id": TICKET, "name": "report.txt", "expected_sha256": sha, "description": "Independent check"},
    }}});
    let published = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": false, "content": [{"type": "text", "text": "{}"}], "structuredContent": {
        "command_id": cmd, "command_outcome": "succeeded", "data": {"id": "att-resumed", "sha256": sha},
    }}});
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 1)
            .into_iter()
            .chain([
                MockReply::Json("200 OK", interrupted.clone()),
                att_catalog(),
                MockReply::Json("200 OK", published),
            ])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_sourceless(&origin, &ids).await;
    let resumed = call_shared(&mut machine, &mut session, report_call(text, &sha, Some(cmd)), Duration::from_secs(5)).await;
    assert_eq!(resumed["result"]["structuredContent"]["data"]["id"], "att-resumed");
    let altered_sha = Digest::hash(b"altered\n").to_string();
    let changed = call_shared(&mut machine, &mut session, report_call("altered\n", &altered_sha, Some(cmd)), Duration::from_secs(5)).await;
    assert_eq!(changed["result"]["structuredContent"]["error"]["code"], "INVALID_INPUT", "{changed}");
    assert_eq!(changed["result"]["structuredContent"]["error"]["details"]["field"], "command_id");
    assert!(reqs.await.unwrap().iter().all(|r| !r.path.starts_with("/upload/")));
}
