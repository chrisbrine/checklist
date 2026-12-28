use super::*;
use crate::commands::mcp::{
    channel::{LiveBinding, StagedFile},
    decode_mcp_request,
    tests::upload_retry::{PROOF, fake_server},
};
use std::{fs::File, time::Duration};

pub(in crate::commands::mcp::channel) fn worker_binding() -> BrokerBinding {
    serde_json::from_value(json!({
        "provider":"codex","native_installation":"fixture","conversation":"fixture",
        "workspace_id":"workspace","root_ref":"root","root_fingerprint":"ab".repeat(32),
        "binding_scope":"codex_container","roles":["worker"],"capabilities":["attachment_add"],
    }))
    .unwrap()
}

pub(in crate::commands::mcp::channel) struct WorkspaceFile;

impl SourceCapture for WorkspaceFile {
    fn stage_evidence_file(
        &self,
        target: (&str, &str),
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        assert_eq!(target, ("ticket", "claim"));
        self.stage_file(path, limit, deadline)
    }
    fn stage_file(&self, path: &str, _: u64, _: Instant) -> io::Result<(StagedFile, u64, String)> {
        assert_eq!(path, "review.patch");
        let bytes = include_bytes!("../source_upload/archive.fixture");
        let file = File::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/mcp/channel/source_upload/archive.fixture"
        ))?;
        Ok((
            file.into(),
            bytes.len() as u64,
            Digest::hash(bytes).to_string(),
        ))
    }
}

#[tokio::test]
async fn unavailable_reservation_reaches_managed_attachment_caller_before_dispatch() {
    let command = Uuid::new_v4();
    let receipt = json!({"command_id":command,"error":{"code":"RECEIPT_UNAVAILABLE","details":{}}});
    let (session, requests) = fake_server(vec![
        (
            "200 OK",
            json!({"command_id":command,"command_admission":PROOF}),
        ),
        ("409 Conflict", receipt.clone()),
    ])
    .await;
    let request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
        "name":"attachment_add","arguments":{"project_id":"project","task_id":"ticket","path":"review.patch"}}});
    let (binding, source): (_, Arc<dyn SourceCapture>) =
        (worker_binding(), Arc::new(WorkspaceFile));
    let mut verify = async |_| Ok(None);
    let mut live = LiveBinding::new(Some(&source), &mut verify);
    let deadline = Instant::now() + Duration::from_secs(5);
    let reply = exchange(
        Asset::local_call(&request).unwrap(),
        (&mut Mcp::new(session), &binding),
        &mut live,
        request,
        (deadline, async |_| {
            panic!("attachment dispatched without a transfer handle")
        }),
    )
    .await;
    let (result, data) = (&reply["result"], &reply["result"]["structuredContent"]);
    assert_eq!(result["isError"], true);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&command.to_string())
    );
    assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(data["error"]["details"]["reservation_receipt"], receipt);
    assert_eq!(data["write_outcome"], "unknown");
    assert_eq!(data["recovery"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(
        data["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert!(data.get("command_id").is_none() && data.get("command_outcome").is_none());
    let paths: Vec<_> = requests
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(
        paths,
        ["/v1/command-admissions", "/v1/projects/project/uploads"]
    );
}

#[tokio::test]
async fn local_asset_replay_receipt_retains_its_checkout() {
    let (session, requests) = fake_server(Vec::new()).await;
    let mut mcp = Mcp::new(session);
    assert!(mcp.can_release_checkout());
    let (command, basis, args) = (
        Uuid::new_v4(),
        Digest::hash(b"local-source"),
        json!({"staged_upload":"fixture"}),
    );
    mcp.stages.remember(Some(command), basis, args.clone());
    assert!(!mcp.can_release_checkout());
    assert_eq!(mcp.stages.restore(command, basis).ok(), Some(args));
    let changed = failure_reply(
        json!(7),
        mcp.stages
            .restore(command, Digest::hash(b"changed"))
            .err()
            .unwrap(),
    );
    assert_eq!(
        changed["result"]["structuredContent"]["error"]["details"]["field"],
        "command_id"
    );
    assert!(requests.await.unwrap().is_empty());
}

#[tokio::test]
async fn expired_local_asset_receipt_releases_its_checkout() {
    let (session, requests) = fake_server(Vec::new()).await;
    let mut mcp = Mcp::new(session);
    let (command, basis) = (Uuid::new_v4(), Digest::hash(b"local-source"));
    mcp.stages
        .remember(Some(command), basis, json!({"staged_upload":"fixture"}));
    assert!(!mcp.can_release_checkout());
    mcp.stages.expire_for_test();
    assert!(mcp.can_release_checkout());
    assert!(mcp.stages.restore(command, basis).is_err());
    assert!(requests.await.unwrap().is_empty());
}

#[test]
fn local_asset_reserves_envelope_growth_before_upload() {
    for (asset, arguments) in [
        (
            Asset::Attachment,
            json!({"project_id":"project","task_id":"task","path":"file.txt"}),
        ),
        (
            Asset::Icon,
            json!({"project_id":"project","path":"file.png"}),
        ),
    ] {
        let mut request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":asset.name(),"arguments":arguments,"_meta":{"fixture":""}
        }});
        let input = LocalInput::new(asset, arguments.as_object().unwrap().clone())
            .ok()
            .unwrap();
        assert!(check_forward_size(&input, asset, &request).is_ok());
        let available = 1024 * 1024 - serde_json::to_vec(&request).unwrap().len();
        request["params"]["_meta"]["fixture"] = json!("x".repeat(available));
        assert!(decode_mcp_request(&serde_json::to_vec(&request).unwrap()).is_ok());
        assert!(check_forward_size(&input, asset, &request).is_err());
    }
}

fn report_args(text: &str) -> Value {
    json!({
        "project_id":"project", "task_id":"ticket", "name":"result.txt",
        "description":"Independent check of build 135", "mode":"managed",
        "source":{"kind":"report_text","text":text}, "expected_sha256":Digest::hash(text.as_bytes()),
    })
}

#[test]
fn report_requires_one_bounded_literal_and_never_takes_authority_fields() {
    let at_limit = "é".repeat(32768);
    let args = report_args(&at_limit);
    let parse =
        |value: &Value| LocalInput::new(Asset::Attachment, value.as_object().unwrap().clone());
    let parsed = parse(&args).ok().unwrap();
    let normalized = parsed.staged_arguments(
        Asset::Attachment,
        Digest::hash(at_limit.as_bytes()),
        "upload",
    );
    assert_eq!(normalized["description"], args["description"]);
    assert!(normalized.get("source").is_none());
    for missing in ["name", "expected_sha256", "task_id", "project_id"] {
        let mut bad = args.clone();
        bad.as_object_mut().unwrap().remove(missing);
        assert!(parse(&bad).is_err(), "{missing}");
    }
    for extra in [
        json!({"mode":"external_reference"}),
        json!({"expected_sha256":null}),
        json!({"expected_sha256":"bogus"}),
        json!({"name":"../outside.txt"}),
        json!({"author":"checker"}),
        json!({"staged_upload":"other"}),
        json!({"path":"some-file"}),
        json!({"source":{"kind":"report_text","text":"ok","path":"file"}}),
        json!({"source":{"kind":"report_text","text":12}}),
        json!({"source":{"kind":"report_text","text":"","root_id":"other"}}),
    ] {
        let mut bad = args.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(parse(&bad).is_err(), "{extra}");
    }
    for bad in [
        report_args(""),
        report_args("a\0b"),
        report_args(&(at_limit + "x")),
    ] {
        assert!(parse(&bad).is_err());
    }
    assert!(LocalInput::new(Asset::Icon, args.as_object().unwrap().clone()).is_err());
}

#[tokio::test]
async fn report_needs_live_session_capability_and_correct_bytes_before_reservation() {
    let source: Arc<dyn SourceCapture> = Arc::new(WorkspaceFile);
    let (session, requests) = fake_server(Vec::new()).await;
    let mut mcp = Mcp::new(session);
    for (workspace, allowed, current, code) in [
        (false, false, true, "FORBIDDEN"),
        (false, true, false, "FILE_ACCESS_REQUIRED"),
        (false, true, true, "SOURCE_CHANGED"),
        (true, false, true, "FORBIDDEN"),
        (true, true, false, "FILE_ACCESS_REQUIRED"),
        (true, true, true, "SOURCE_CHANGED"),
    ] {
        check_report_refusal(
            &mut mcp,
            workspace.then_some(&source),
            allowed,
            current,
            code,
        )
        .await;
    }
    assert!(requests.await.unwrap().is_empty());
}

async fn check_report_refusal(
    mcp: &mut Mcp,
    source: Option<&Arc<dyn SourceCapture>>,
    allowed: bool,
    current: bool,
    code: &str,
) {
    let mut args = report_args("original\n");
    args["source"]["text"] = json!("original");
    let request = json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"attachment_add","arguments":args}});
    let mut binding = worker_binding();
    if !allowed {
        binding.capabilities.clear();
    }
    let mut verify = async |_| {
        current
            .then_some(None)
            .ok_or_else(|| io::Error::other("revoked"))
    };
    let mut live = LiveBinding::new(source, &mut verify);
    let reply = exchange(
        Asset::local_call(&request).unwrap(),
        (mcp, &binding),
        &mut live,
        request,
        (Instant::now() + Duration::from_secs(5), async |_| {
            panic!("unexpected dispatch")
        }),
    )
    .await;
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], code);
    let expected_outcome = if code == "SOURCE_CHANGED" {
        "terminal_failure"
    } else {
        "rejected_before_execution"
    };
    let expected_policy = if code == "FORBIDDEN" {
        "do_not_retry"
    } else {
        "new_intent_after_change"
    };
    assert_eq!(data["write_outcome"], expected_outcome);
    assert_eq!(data["recovery"]["code"], code);
    assert_eq!(data["recovery"]["retry"]["intent_policy"], expected_policy);
    assert!(data.get("command_id").is_none());
    assert!(!reply.to_string().contains("original"));
}
