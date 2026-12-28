use super::*;
use crate::commands::mcp::{
    channel::{LiveBinding, StagedFile},
    tests::upload_retry::{Request, fake_server},
};
use std::{fs::File, time::Duration};

const FIXTURE: &[u8] = include_bytes!("../source_upload/archive.fixture");
const FIXTURE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/mcp/channel/source_upload/archive.fixture"
);

struct StubSource {
    mode: &'static str,
}

impl SourceCapture for StubSource {
    fn stage_file(&self, _: &str, _: u64, _: Instant) -> io::Result<(StagedFile, u64, String)> {
        if self.mode == "missing" {
            return Err(io::Error::new(io::ErrorKind::NotFound, "missing file"));
        }
        let sha = if self.mode == "changed" {
            Digest::hash(b"different-bytes")
        } else {
            Digest::hash(FIXTURE)
        };
        Ok((
            File::open(FIXTURE_PATH)?.into(),
            FIXTURE.len() as u64,
            sha.to_string(),
        ))
    }
}

fn rpc(is_error: bool, structured: Value) -> Value {
    json!({"jsonrpc":"2.0","id":9,"result":{"isError":is_error,"content":[{"type":"text","text":"{}"}],"structuredContent":structured}})
}
fn retry_req(command: Uuid, task: &str, desc: Option<&str>) -> Value {
    let mut args =
        json!({"project_id":"project","task_id":task,"path":"review.patch","command_id":command});
    if let Some(d) = desc {
        args["description"] = json!(d);
    }
    json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"attachment_add","arguments":args}})
}

async fn run_retry(
    responses: Vec<(&'static str, Value)>,
    mode: &'static str,
    request: Value,
) -> (Value, Vec<Request>) {
    let (session, requests) = fake_server(responses).await;
    let (b, source): (_, Arc<dyn SourceCapture>) =
        (tests::worker_binding(), Arc::new(StubSource { mode }));
    let mut verify = async |_| Ok(None);
    let mut live = LiveBinding::new(Some(&source), &mut verify);
    let reply = exchange(
        Asset::local_call(&request).unwrap(),
        (&mut Mcp::new(session), &b),
        &mut live,
        request,
        (Instant::now() + Duration::from_secs(5), async |_| Ok(())),
    )
    .await;
    (
        reply["result"]["structuredContent"].clone(),
        requests.await.unwrap(),
    )
}

async fn assert_refused(reply: &Value, mode: &'static str, request: Value, code: &str) {
    let (data, requests) = run_retry(vec![("200 OK", reply.clone())], mode, request).await;
    assert_eq!(data["error"]["code"], code);
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn prior_committed_returns_receipt_even_when_local_file_is_absent_and_rejects_mismatch() {
    let (cmd, sha) = (Uuid::new_v4(), Digest::hash(FIXTURE));
    let committed = rpc(
        false,
        json!({
            "command_id":cmd,"command_outcome":"succeeded",
            "data":{"id":"att-1","project_id":"project","task_id":"ticket","name":"review.patch","sha256":sha},
            "attachment_recovery":{"resume_stage":"committed","resumable":false,"task_id":"ticket","name":"review.patch","expected_sha256":sha}
        }),
    );
    let request = retry_req(cmd, "ticket", None);
    let (data, requests) = run_retry(
        vec![("200 OK", committed.clone())],
        "missing",
        request.clone(),
    )
    .await;
    assert_eq!(data["command_outcome"], "succeeded");
    assert_eq!(data["data"]["id"], "att-1");
    assert_eq!((requests.len(), requests[0].path.as_str()), (1, "/mcp"));
    let wrong_task = retry_req(cmd, "other-ticket", None);
    assert_refused(&committed, "present", wrong_task, "IDEMPOTENCY_CONFLICT").await;
    assert_refused(&committed, "changed", request, "SOURCE_CHANGED").await;
}

fn interrupted(cmd: Uuid, upload: Uuid, mut fields: Value) -> Value {
    fields["staged_upload"] = json!(upload);
    fields["resume_stage"] = json!("unstarted");
    fields["resumable"] = json!(true);
    fields["name"] = json!("review.patch");
    fields["expected_sha256"] = json!(Digest::hash(FIXTURE));
    rpc(
        true,
        json!({
            "command_id":cmd,"command_outcome":"rejected",
            "error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":true}},
            "attachment_recovery":fields
        }),
    )
}

async fn assert_resumed(interrupted: &Value, request: Value, attachment: &str) -> Value {
    let cmd = &interrupted["result"]["structuredContent"]["command_id"];
    let catalog = json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{"tools":[{
        "name":"attachment_add","inputSchema":{"type":"object","properties":{"command_id":{"type":"string"}}}
    }]}});
    let published = rpc(
        false,
        json!({
            "command_id":cmd,"command_outcome":"succeeded","data":{"id":attachment,"sha256":Digest::hash(FIXTURE)}
        }),
    );
    let replies = vec![
        ("200 OK", interrupted.clone()),
        ("200 OK", catalog),
        ("200 OK", published),
    ];
    let (data, requests) = run_retry(replies, "present", request).await;
    assert_eq!(data["command_outcome"], "succeeded");
    assert_eq!(data["data"]["id"], attachment);
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        ["/mcp"; 3]
    );
    assert_eq!(requests[0].body["params"]["name"], "command_status");
    let params = &requests[2].body["params"];
    assert_eq!(params["name"], "attachment_add");
    assert!(params["_meta"].get("checklist/command-admission").is_none());
    params["arguments"].clone()
}

#[tokio::test]
async fn recoverable_interrupted_resumes_via_replay_retained_with_zero_reupload() {
    let (cmd, upload) = (Uuid::new_v4(), Uuid::new_v4());
    let fields = json!({"task_id":"ticket","description":"kept"});
    let reply = interrupted(cmd, upload, fields);
    let request = retry_req(cmd, "ticket", Some("kept"));
    let args = assert_resumed(&reply, request.clone(), "att-2").await;
    assert_eq!(args["staged_upload"], upload.to_string());
    assert_eq!(args["expected_sha256"], Digest::hash(FIXTURE).to_string());
    assert_eq!(args["description"], "kept");
    assert_refused(&reply, "changed", request, "SOURCE_CHANGED").await;
    let altered = retry_req(cmd, "ticket", Some("altered"));
    assert_refused(&reply, "present", altered, "IDEMPOTENCY_CONFLICT").await;
}

#[tokio::test]
async fn non_resumable_and_transport_errors_return_structured_reconciliation() {
    let cmd = Uuid::new_v4();
    let request = retry_req(cmd, "ticket", None);
    let non_resumable = rpc(
        true,
        json!({
            "command_id":cmd,"command_outcome":"unknown","error":{"code":"OPERATION_INTERRUPTED","details":{"recoverable":false}},
            "attachment_recovery":{"resume_stage":"uncertain","resumable":false},"reconciliation":{"outcome":"uncertain","definitive":false}
        }),
    );
    let (data, requests) =
        run_retry(vec![("200 OK", non_resumable)], "present", request.clone()).await;
    assert_eq!(data["error"]["code"], "OPERATION_INTERRUPTED");
    assert_eq!(data["attachment_recovery"]["resume_stage"], "uncertain");
    assert_eq!(data["reconciliation"]["outcome"], "uncertain");
    assert_eq!(requests.len(), 1);
    let forbidden = rpc(
        true,
        json!({"error":{"code":"FORBIDDEN","details":{}},"reconciliation":{"outcome":"unavailable","definitive":false}}),
    );
    assert_refused(&forbidden, "present", request.clone(), "FORBIDDEN").await;
    let responses = vec![("503 Service Unavailable", json!({}))];
    let (data, _) = run_retry(responses, "present", request).await;
    assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    let rec = &data["reconciliation"];
    assert_eq!(rec["method"], "attachment_add");
    assert_eq!(rec["project_id"], "project");
    assert_eq!(rec["next_read"]["tool"], "command_status");
}

#[tokio::test]
async fn display_key_task_id_matches_task_key_and_rejects_mismatch() {
    let cmd = Uuid::new_v4();
    let fields = json!({"task_id":"00000000-0000-0000-0000-000000000001","task_key":"T-1"});
    let reply = interrupted(cmd, Uuid::new_v4(), fields);
    let args = assert_resumed(&reply, retry_req(cmd, "T-1", None), "att-3").await;
    assert_eq!(args["task_id"], "T-1");
    let mismatch = retry_req(cmd, "T-2", None);
    assert_refused(&reply, "present", mismatch, "IDEMPOTENCY_CONFLICT").await;
}
