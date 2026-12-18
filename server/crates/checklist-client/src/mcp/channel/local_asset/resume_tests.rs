use super::*;
use crate::commands::mcp::{channel::{LiveBinding, StagedFile}, tests::upload_retry::fake_server};
use std::{fs::File, time::Duration};

const FIXTURE: &[u8] = include_bytes!("../source_upload/archive.fixture");
const FIXTURE_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/mcp/channel/source_upload/archive.fixture");

fn binding() -> BrokerBinding {
    let mut b = BrokerBinding {
        provider: "claude".into(), native_installation: "resume-host".into(),
        conversation: "resume-conv".into(), subagent: None, parent_session: None,
        workspace_id: "ws-resume".into(), root_ref: "root-resume".into(),
        root_fingerprint: Digest::hash(b"resume-root"), binding_scope: "claude_container".into(),
        roles: Default::default(), capabilities: Default::default(),
    };
    b.roles.insert("worker".into());
    b.capabilities.insert("attachment_add".into());
    b
}

struct StubSource { mode: &'static str }

impl SourceCapture for StubSource {
    fn stage_file(&self, _: &str, _: u64, _: Instant) -> io::Result<(StagedFile, u64, String)> {
        if self.mode == "missing" { return Err(io::Error::new(io::ErrorKind::NotFound, "missing file")); }
        let sha = if self.mode == "changed" { Digest::hash(b"different-bytes") } else { Digest::hash(FIXTURE) };
        Ok((File::open(FIXTURE_PATH)?.into(), FIXTURE.len() as u64, sha.to_string()))
    }
}

fn rpc(is_error: bool, structured: Value) -> Value {
    json!({"jsonrpc":"2.0","id":9,"result":{"isError":is_error,"content":[{"type":"text","text":"{}"}],"structuredContent":structured}})
}
fn retry_req(command: Uuid, task: &str, desc: Option<&str>) -> Value {
    let mut args = json!({"project_id":"project","task_id":task,"path":"review.patch","command_id":command});
    if let Some(d) = desc { args["description"] = json!(d); }
    json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"attachment_add","arguments":args}})
}

async fn run_retry(
    responses: Vec<(&'static str, Value)>, mode: &'static str, request: Value,
) -> (Value, Vec<crate::commands::mcp::tests::upload_retry::Request>) {
    let (session, requests) = fake_server(responses).await;
    let (b, source): (_, Arc<dyn SourceCapture>) = (binding(), Arc::new(StubSource { mode }));
    let mut verify = async |_| Ok(None);
    let mut live = LiveBinding::new(Some(&source), &mut verify);
    let reply = exchange(
        Asset::local_call(&request).unwrap(), (&mut Mcp::new(session), &b), &mut live,
        request, (Instant::now() + Duration::from_secs(5), async |_| Ok(())),
    ).await;
    (reply, requests.await.unwrap())
}

#[tokio::test]
async fn prior_committed_returns_receipt_even_when_local_file_is_absent_and_rejects_mismatch() {
    let (cmd, sha) = (Uuid::new_v4(), Digest::hash(FIXTURE).to_string());
    let committed = rpc(false, json!({
        "command_id":cmd,"command_outcome":"succeeded",
        "data":{"id":"att-1","project_id":"project","task_id":"ticket","name":"review.patch","sha256":sha},
        "attachment_recovery":{"resume_stage":"committed","resumable":false,"task_id":"ticket","name":"review.patch","expected_sha256":sha}
    }));
    let (reply, reqs) = run_retry(vec![("200 OK", committed.clone())], "missing", retry_req(cmd, "ticket", None)).await;
    assert_eq!(reply["result"]["structuredContent"]["command_outcome"], "succeeded");
    assert_eq!(reply["result"]["structuredContent"]["data"]["id"], "att-1");
    assert_eq!((reqs.len(), reqs[0].path.as_str()), (1, "/mcp"));
    let (conflict, _) = run_retry(vec![("200 OK", committed.clone())], "present", retry_req(cmd, "other-ticket", None)).await;
    assert_eq!(conflict["result"]["structuredContent"]["error"]["code"], "IDEMPOTENCY_CONFLICT");
    let (changed, _) = run_retry(vec![("200 OK", committed)], "changed", retry_req(cmd, "ticket", None)).await;
    assert_eq!(changed["result"]["structuredContent"]["error"]["code"], "SOURCE_CHANGED");
}

#[tokio::test]
async fn recoverable_interrupted_resumes_via_replay_retained_with_zero_reupload() {
    let (cmd, upload, sha) = (Uuid::new_v4(), Uuid::new_v4(), Digest::hash(FIXTURE).to_string());
    let interrupted = rpc(true, json!({
        "command_id":cmd,"command_outcome":"rejected",
        "error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":true}},
        "attachment_recovery":{"resume_stage":"unstarted","resumable":true,"staged_upload":upload,"task_id":"ticket","name":"review.patch","expected_sha256":sha,"description":"kept"}
    }));
    let catalog = json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{"tools":[{"name":"attachment_add","inputSchema":{"type":"object","properties":{"command_id":{"type":"string"}}}}]}});
    let published = rpc(false, json!({"command_id":cmd,"command_outcome":"succeeded","data":{"id":"att-2","sha256":sha}}));
    let (reply, reqs) = run_retry(vec![("200 OK", interrupted.clone()), ("200 OK", catalog), ("200 OK", published)], "present", retry_req(cmd, "ticket", Some("kept"))).await;
    assert_eq!(reply["result"]["structuredContent"]["command_outcome"], "succeeded");
    assert_eq!(reply["result"]["structuredContent"]["data"]["id"], "att-2");
    assert_eq!(reqs.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["/mcp", "/mcp", "/mcp"]);
    assert_eq!(reqs[0].body["params"]["name"], "command_status");
    let body = &reqs[2].body;
    assert_eq!(body["params"]["name"], "attachment_add");
    assert_eq!(body["params"]["arguments"]["staged_upload"], upload.to_string());
    assert_eq!(body["params"]["arguments"]["expected_sha256"], sha);
    assert_eq!(body["params"]["arguments"]["description"], "kept");
    assert!(body["params"]["_meta"].get("checklist/command-admission").is_none());
    let (changed, reqs) = run_retry(vec![("200 OK", interrupted.clone())], "changed", retry_req(cmd, "ticket", Some("kept"))).await;
    assert_eq!((changed["result"]["structuredContent"]["error"]["code"].as_str(), reqs.len()), (Some("SOURCE_CHANGED"), 1));
    let (mismatch, reqs) = run_retry(vec![("200 OK", interrupted)], "present", retry_req(cmd, "ticket", Some("altered"))).await;
    assert_eq!((mismatch["result"]["structuredContent"]["error"]["code"].as_str(), reqs.len()), (Some("IDEMPOTENCY_CONFLICT"), 1));
}

#[tokio::test]
async fn non_resumable_and_transport_errors_return_structured_reconciliation() {
    let cmd = Uuid::new_v4();
    let non_resumable = rpc(true, json!({
        "command_id":cmd,"command_outcome":"unknown","error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":false}},
        "attachment_recovery":{"resume_stage":"uncertain","resumable":false},"reconciliation":{"outcome":"uncertain","definitive":false}
    }));
    let (reply, reqs) = run_retry(vec![("200 OK", non_resumable)], "present", retry_req(cmd, "ticket", None)).await;
    let sc = &reply["result"]["structuredContent"];
    assert_eq!((sc["error"]["code"].as_str(), sc["attachment_recovery"]["resume_stage"].as_str(), sc["reconciliation"]["outcome"].as_str(), reqs.len()), (Some("OPERATION_INTERRUPTED"), Some("uncertain"), Some("uncertain"), 1));
    let forbidden = rpc(true, json!({"error":{"code":"FORBIDDEN","details":{}},"reconciliation":{"outcome":"unavailable","definitive":false}}));
    let (reply, _) = run_retry(vec![("200 OK", forbidden)], "present", retry_req(cmd, "ticket", None)).await;
    assert_eq!(reply["result"]["structuredContent"]["error"]["code"], "FORBIDDEN");
    let (dropped, _) = run_retry(vec![("503 Service Unavailable", json!({}))], "present", retry_req(cmd, "ticket", None)).await;
    let sc = &dropped["result"]["structuredContent"];
    assert_eq!((sc["error"]["code"].as_str(), sc["reconciliation"]["method"].as_str(), sc["reconciliation"]["project_id"].as_str(), sc["reconciliation"]["next_read"]["tool"].as_str()), (Some("COMMAND_OUTCOME_UNKNOWN"), Some("attachment_add"), Some("project"), Some("command_status")));
}

#[tokio::test]
async fn display_key_task_id_matches_task_key_and_rejects_mismatch() {
    let (cmd, upload, sha) = (Uuid::new_v4(), Uuid::new_v4(), Digest::hash(FIXTURE).to_string());
    let interrupted = rpc(true, json!({
        "command_id":cmd,"command_outcome":"rejected",
        "error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":true}},
        "attachment_recovery":{"resume_stage":"unstarted","resumable":true,"staged_upload":upload,"task_id":"00000000-0000-0000-0000-000000000001","task_key":"T-1","name":"review.patch","expected_sha256":sha}
    }));
    let catalog = json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{"tools":[{"name":"attachment_add","inputSchema":{"type":"object","properties":{"command_id":{"type":"string"}}}}]}});
    let published = rpc(false, json!({"command_id":cmd,"command_outcome":"succeeded","data":{"id":"att-3","sha256":sha}}));
    let (reply, reqs) = run_retry(vec![("200 OK", interrupted.clone()), ("200 OK", catalog), ("200 OK", published)], "present", retry_req(cmd, "T-1", None)).await;
    assert_eq!((reply["result"]["structuredContent"]["command_outcome"].as_str(), reqs.len()), (Some("succeeded"), 3));
    assert_eq!(reqs[2].body["params"]["arguments"]["task_id"], "T-1");
    let (mismatch, reqs) = run_retry(vec![("200 OK", interrupted)], "present", retry_req(cmd, "T-2", None)).await;
    assert_eq!((mismatch["result"]["structuredContent"]["error"]["code"].as_str(), reqs.len()), (Some("IDEMPOTENCY_CONFLICT"), 1));
}
