use super::*;
use crate::commands::mcp::decode_mcp_request;

#[test]
fn local_asset_only_accepts_owned_path_selectors_and_replays_original_intent() {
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
    let history = StageReceipts::default();
    let command = Uuid::new_v4();
    let basis = Digest::hash(b"local-source");
    let args = json!({"staged_upload":"fixture"});
    history.remember(Some(command), basis, args.clone());
    assert_eq!(history.restore(command, basis).ok(), Some(args));
    assert!(history.restore(command, Digest::hash(b"changed")).is_err());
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
        let available = 256 * 1024 - serde_json::to_vec(&request).unwrap().len();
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
