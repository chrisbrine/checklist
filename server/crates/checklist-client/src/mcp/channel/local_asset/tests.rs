use super::*;
use crate::commands::mcp::decode_mcp_request;
use crate::commands::mcp::{
    channel::LiveBinding,
    tests::upload_retry::{PROOF, fake_server},
};
use std::{fs::File, time::Duration};

struct WorkspaceFile;

impl SourceCapture for WorkspaceFile {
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
    let binding = serde_json::from_value(json!({
        "provider":"codex","native_installation":"fixture","conversation":"fixture",
        "workspace_id":"workspace","root_ref":"root","root_fingerprint":"ab".repeat(32),
        "binding_scope":"codex_container","roles":["worker"],"capabilities":["attachment_add"],
    }))
    .unwrap();
    let source: Arc<dyn SourceCapture> = Arc::new(WorkspaceFile);
    let mut verify = async |_| Ok(None);
    let mut live = LiveBinding::new(Some(&source), &mut verify);
    let deadline = Instant::now() + Duration::from_secs(5);
    let reply = Asset::local_call(&request)
        .unwrap()
        .exchange(
            &mut Mcp::new(session),
            &binding,
            &mut live,
            request,
            (deadline, async |_| {
                panic!("attachment dispatched without a transfer handle")
            }),
        )
        .await;
    let result = &reply["result"];
    let data = &result["structuredContent"];
    assert_eq!(result["isError"], true);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&command.to_string())
    );
    assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(data["error"]["details"]["reservation_receipt"], receipt);
    assert!(data.get("command_id").is_none() && data.get("command_outcome").is_none());
    let requests = requests.await.unwrap();
    let paths: Vec<_> = requests
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(
        paths,
        ["/v1/command-admissions", "/v1/projects/project/uploads"]
    );
}

#[test]
fn local_asset_only_accepts_owned_path_selectors() {
    let input = json!({"project_id":"project","task_id":"task","source":{"kind":"workspace_file","path":"release.txt"}});
    let parsed = LocalInput::new(Asset::Attachment, input.as_object().unwrap().clone())
        .ok()
        .unwrap();
    assert_eq!(parsed.path, "release.txt");
    assert!(parsed.args.get("source").is_none());
    for extra in [
        json!({"path":"other.txt"}),
        json!({"mode":"external_reference"}),
        json!({"staged_upload":"unavailable"}),
        json!({"expected_revision":-1}),
        json!({"source":{"path":"release.txt"}}),
        json!({"source":{"kind":null,"path":"release.txt"}}),
        json!({"source":{"kind":"other","path":"release.txt"}}),
        json!({"source":{"path":"release.txt","authority":"other"}}),
    ] {
        let mut bad = input.as_object().unwrap().clone();
        bad.extend(extra.as_object().unwrap().clone());
        assert!(LocalInput::new(Asset::Attachment, bad).is_err());
    }
}

#[tokio::test]
async fn local_asset_replay_receipt_retains_its_checkout() {
    let (session, requests) = fake_server(Vec::new()).await;
    let mut mcp = Mcp::new(session);
    assert!(mcp.can_release_checkout());
    let command = Uuid::new_v4();
    let basis = Digest::hash(b"local-source");
    let args = json!({"staged_upload":"fixture"});
    mcp.stages.remember(Some(command), basis, args.clone());
    assert!(!mcp.can_release_checkout());
    assert_eq!(mcp.stages.restore(command, basis).ok(), Some(args));
    assert!(mcp.stages.restore(command, Digest::hash(b"changed")).is_err());
    assert!(requests.await.unwrap().is_empty());
}
#[test]
fn both_brokers_route_each_local_selector_through_the_same_asset_parser() {
    for (name, arguments, expected_path, limit) in [
        (
            "attachment_add",
            json!({"project_id":"project","task_id":"ticket","path":"notes.txt"}),
            "notes.txt",
            500 * 1024 * 1024,
        ),
        (
            "attachment_add",
            json!({"project_id":"project","task_id":"ticket","source":{"kind":"workspace_file","path":"report.txt"}}),
            "report.txt",
            500 * 1024 * 1024,
        ),
        (
            "project_icon_import",
            json!({"project_id":"project","path":"image.webp"}),
            "image.webp",
            5 * 1024 * 1024,
        ),
    ] {
        let request = json!({"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let asset = Asset::local_call(&request).unwrap();
        assert_eq!(asset.max_bytes(), limit);
        let parsed = LocalInput::new(asset, arguments.as_object().unwrap().clone())
            .ok()
            .unwrap();
        assert_eq!(parsed.path, expected_path);
    }
    for name in ["attachment_add", "project_icon_import"] {
        let staged = json!({"method":"tools/call","params":{"name":name,"arguments":{"staged_upload":Uuid::new_v4()}}});
        assert!(Asset::local_call(&staged).is_none());
    }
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
        assert!(input.check_forwarded_size(asset, &request).is_ok());
        let available = 1024 * 1024 - serde_json::to_vec(&request).unwrap().len();
        request["params"]["_meta"]["fixture"] = json!("x".repeat(available));
        assert!(decode_mcp_request(&serde_json::to_vec(&request).unwrap()).is_ok());
        assert!(input.check_forwarded_size(asset, &request).is_err());
    }
}

#[test]
fn local_icon_header_accepts_png_jpeg_webp_and_refuses_other_content() {
    for header in [
        b"\x89PNG\r\n\x1a\n1234",
        b"\xff\xd8JPEGbytes!",
        b"RIFF1234WEBP",
    ] {
        assert!(icon_header(header));
    }
    for header in [b"RIFF1234WAVE", b"<svg>payload", b"GIF89asample"] {
        assert!(!icon_header(header));
    }
}
