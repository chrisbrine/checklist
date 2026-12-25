//! CL-879: a ticket key works for claim files, and a claim folder never serves another ticket.

mod refusals;
mod ticket_reads;

use crate::harness::{
    ARCHIVE, FixtureIds, HttpReq, MockReply, call_shared, start_mock, test_binding, test_machine,
};
use checklist_client::commands::{
    Digest, Machine,
    mcp::channel::{SharedEnrollment, SourceCapture, StagedFile},
};
use serde_json::{Value, json};
use std::{fs::File, io, sync::Arc, time::Duration};
use tokio::{task::JoinHandle, time::Instant};
use uuid::Uuid;

const TICKET: &str = "00000000-0000-0000-0000-000000000007";
const OTHER: &str = "00000000-0000-0000-0000-000000000008";
const TOOLS: [&str; 5] = [
    "attachment_add",
    "project_icon_import",
    "media_intake_preview",
    "import_preview",
    "import_commit",
];

/// Holds one file in the claim folder of `TICKET`.
struct ClaimFolder;

impl SourceCapture for ClaimFolder {
    fn hash_workspace_file(&self, path: &str, _: Instant) -> io::Result<Value> {
        let digest = Digest::hash(ARCHIVE);
        Ok(json!({"relative_path":path,"size":ARCHIVE.len(),"sha256":digest}))
    }

    fn stage_evidence_file(
        &self,
        target: (&str, &str),
        path: &str,
        _: u64,
        _: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        assert_eq!((target, path), ((TICKET, "claim-1"), "logs/run.txt"));
        let fixture = "/src/mcp/channel/source_upload/archive.fixture";
        let file = File::open(format!("{}{fixture}", env!("CARGO_MANIFEST_DIR")))?;
        let digest = Digest::hash(ARCHIVE).to_string();
        Ok((file.into(), ARCHIVE.len() as u64, digest))
    }
}

/// One enrolled channel, and the requests of its enrollment and of `script`.
type Channel = (Machine, SharedEnrollment, JoinHandle<Vec<HttpReq>>);

async fn enroll(script: impl FnOnce(&str) -> Vec<MockReply>) -> Channel {
    let ids = FixtureIds::new();
    let (origin, requests) = start_mock(|origin| {
        let enrolled = ids.enroll_replies(origin, 600, 21).into_iter();
        enrolled.chain(script(origin)).collect()
    })
    .await;
    let machine = test_machine(&origin, &ids);
    let mut binding = test_binding();
    binding.capabilities.extend(TOOLS.map(String::from));
    let mut verify = async |_| Ok(None);
    let source: Arc<dyn SourceCapture> = Arc::new(ClaimFolder);
    let enrolled = SharedEnrollment::enroll(&machine, &binding, &mut verify, Some(source));
    let session = enrolled.await.unwrap();
    (machine, session, requests)
}

/// Send `calls` on one enrolled channel. Return the reply data and the requests after enrollment.
async fn send(
    calls: Vec<Value>,
    script: impl FnOnce(&str) -> Vec<MockReply>,
) -> (Vec<Value>, Vec<HttpReq>) {
    let (mut machine, mut session, requests) = enroll(script).await;
    let mut replies = Vec::new();
    for call in calls {
        let budget = Duration::from_secs(5);
        let mut reply = call_shared(&mut machine, &mut session, call, budget).await;
        replies.push(reply["result"]["structuredContent"].take());
    }
    (replies, requests.await.unwrap().split_off(2))
}

async fn send_one(
    call: Value,
    script: impl FnOnce(&str) -> Vec<MockReply>,
) -> (Value, Vec<HttpReq>) {
    let (mut replies, requests) = send(vec![call], script).await;
    (replies.remove(0), requests)
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
}

fn ticket(id: &str, key: &str) -> MockReply {
    let ticket = json!({"id":id,"key":key,"project_id":"project"});
    MockReply::Json("200 OK", json!({"data":ticket}))
}

fn mcp_reply(id: Value, result: Value) -> MockReply {
    MockReply::Json("200 OK", json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn catalog() -> MockReply {
    let tool = json!({"name":"attachment_add","inputSchema":{"type":"object","properties":{}}});
    mcp_reply(json!("checklist-catalog"), json!({"tools":[tool]}))
}

fn by_selector(ticket: &str) -> Value {
    json!({"project_id":"project","task_id":ticket,"source":{
        "kind":"attempt_evidence","task_id":TICKET,"attempt_id":"claim-1","path":"logs/run.txt"}})
}

fn by_path(ticket: &str) -> Value {
    let path = format!("/tmp/checklist-evidence/{TICKET}/claim-1/evidence/logs/run.txt");
    json!({"project_id":"project","task_id":ticket,"path":path})
}

#[tokio::test]
async fn an_internal_id_attaches_without_a_ticket_read() {
    let script = |_: &str| vec![MockReply::Json("503 Service Unavailable", json!({}))];
    let request = call("attachment_add", by_selector(TICKET));
    let (_, requests) = send_one(request, script).await;
    assert_eq!(requests[0].path, "/v1/command-admissions");
}

#[tokio::test]
async fn a_claim_folder_of_another_ticket_refuses_before_any_upload() {
    let other_ticket = |_: &str| vec![ticket(OTHER, "T-8")];
    for arguments in [
        by_selector("T-8"),
        by_path("T-8"),
        by_selector(OTHER),
        by_path(OTHER),
    ] {
        let (data, requests) = send_one(call("attachment_add", arguments), other_ticket).await;
        assert_field(&data, "task_id");
        let expected = data["error"]["details"]["expected"].as_str().unwrap();
        assert!(expected.contains(TICKET), "{expected}");
        assert_eq!(requests.len(), 1, "only the ticket read may be sent");
    }
    let unknown = |_: &str| vec![MockReply::Json("404 Not Found", json!({}))];
    let (data, _) = send_one(call("attachment_add", by_path("T-9")), unknown).await;
    assert_eq!(data["error"]["code"], "NOT_FOUND");
    assert_eq!(data["error"]["details"]["field"], "task_id");
}

#[tokio::test]
async fn a_replay_with_a_ticket_key_resumes_the_original_claim_file() {
    let (command, upload) = (Uuid::new_v4(), Uuid::new_v4());
    let digest = Digest::hash(ARCHIVE);
    let script = |_: &str| {
        let recovery = json!({"resume_stage":"unstarted","resumable":true,"staged_upload":upload,
            "task_id":TICKET,"task_key":"T-7","name":"run.txt","expected_sha256":digest});
        let interrupted = json!({"command_id":command,"command_outcome":"rejected",
            "error":{"code":"OPERATION_INTERRUPTED","details":{}},"attachment_recovery":recovery});
        let status = json!({"isError":true,"structuredContent":interrupted});
        let done =
            json!({"structuredContent":{"command_id":command,"command_outcome":"succeeded"}});
        vec![
            ticket(TICKET, "T-7"),
            mcp_reply(json!(1), status),
            catalog(),
            mcp_reply(json!(1), done),
        ]
    };
    let mut arguments = by_selector("T-7");
    arguments["command_id"] = json!(command);
    let (data, requests) = send_one(call("attachment_add", arguments), script).await;
    assert_eq!(data["command_outcome"], "succeeded", "{data}");
    let sent = &requests.last().unwrap().body["params"]["arguments"];
    assert_eq!(sent["task_id"], TICKET);
    assert_eq!(sent["staged_upload"], json!(upload));
}

fn assert_field(data: &Value, field: &str) {
    let error = &data["error"];
    assert_eq!(error["code"], "INVALID_INPUT", "{field}: {data}");
    assert_eq!(error["details"]["field"], field, "{data}");
    let expected = error["details"]["expected"].as_str().unwrap_or_default();
    assert!(!expected.is_empty(), "{field}: {data}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|text| text.len() > "INVALID_INPUT".len())
    );
}
