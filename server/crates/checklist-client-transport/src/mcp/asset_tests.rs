use super::*;
use crate::source::failure::failure_reply;
use crate::mcp::asset_input::{Asset, LocalInput};
use checklist_domain::{evidence_wire::{AssetWireError, take_external_source_wire, take_source_wire}, identity::Digest};

#[test]
fn report_guidance_only_on_verified_attachment_channels() {
    for (tool, available) in [
        ("attachment_add", false),
        ("project_icon_import", true),
        ("attachment_add", true),
    ] {
        let mut spec = json!({"name":tool,"description":"Existing instructions."});
        describe_attachment(&mut spec, available);
        let description = spec["description"].as_str().unwrap();
        assert!(description.starts_with("Existing instructions."));
        assert_eq!(
            description.contains("external_reference"),
            available && tool == "attachment_add"
        );
        assert_eq!(description.contains("500 MiB"), tool == "attachment_add");
    }
}

#[test]
fn worker_attachment_schema_matches_host_workspace_capability() {
    let mut no_ws = json!({"name":"attachment_add","description":"Add.",
        "inputSchema":{"properties":{"mode":{"type":"string"}}}});
    describe_attachment(&mut no_ws, false);
    assert_eq!(no_ws["inputSchema"]["properties"]["mode"]["enum"], json!(["managed"]));
    assert!(no_ws["inputSchema"]["properties"]["mode"].get("default").is_none());

    let mut ws = json!({"name":"attachment_add","description":"Add.",
        "inputSchema":{"properties":{"mode":{"type":"string"}}}});
    describe_attachment(&mut ws, true);
    assert_eq!(
        ws["inputSchema"]["properties"]["mode"]["enum"],
        json!(["managed", "external_reference"])
    );
    assert_eq!(ws["inputSchema"]["properties"]["mode"]["default"], "managed");
    let description = ws["description"].as_str().unwrap();
    assert!(description.contains("500 MiB") && description.contains("external_reference"));
    assert!(description.contains("attempt_evidence") && description.contains("scratch_dir"));
}

#[test]
fn attempt_evidence_and_external_reference_selectors_enforce_boundaries() {
    let mut ev = json!({"task_id":"task_1","source":{"kind":"attempt_evidence","task_id":"task_1","attempt_id":"att_1","path":"logs/run.txt"}});
    let (src, name) = take_source_wire(ev.as_object_mut().unwrap()).ok().unwrap();
    assert_eq!(name, "run.txt");
    assert_eq!(src, AssetSource::AttemptEvidence { task_id: "task_1".into(), attempt_id: "att_1".into(), path: "logs/run.txt".into() });

    let mut scratch = json!({"task_id":"task_1","path":"/tmp/checklist-evidence/task_1/att_1/scratch/temp.log"});
    let err = take_source_wire(scratch.as_object_mut().unwrap()).err().unwrap();
    assert!(matches!(err, AssetWireError::Detailed { code, .. } if code == "SCRATCH_EVIDENCE_REFUSED"));

    let mut ext = json!({"mode":"external_reference","path":"dist/build.bin"});
    assert_eq!(take_external_source_wire(ext.as_object_mut().unwrap()).ok().unwrap(), ("dist/build.bin".into(), "build.bin".into()));

    let mut bad_ext = json!({"mode":"external_reference","source":{"kind":"report_text","text":"hi"}});
    assert!(take_external_source_wire(bad_ext.as_object_mut().unwrap()).is_err());

    let large = failure_reply(json!(1), attachment_stage_failure(io::Error::other("FILE_TOO_LARGE")));
    let err_obj = &large["result"]["structuredContent"]["error"];
    assert_eq!(err_obj["code"], "FILE_TOO_LARGE");
    assert!(err_obj["message"].as_str().unwrap().contains("external_reference"));
}

#[test]
fn workspace_tool_catalog_preserves_direct_object_and_upload_selectors() {
    let mut media = json!({"name":"media_intake_preview","description":"Preview.",
    "inputSchema":{"properties":{"sources":{"items":{
        "type":"object","properties":{"object_id":{"type":"string"},"columns":{"type":"object"}},
        "required":["object_id"]
    }}}}});
    let key = "/inputSchema/properties/sources/items";
    let direct = media.pointer(key).unwrap().clone();
    describe_project_files(&mut media, false);
    assert_eq!(media.pointer(key), Some(&direct));
    describe_project_files(&mut media, true);
    assert_eq!(media.pointer(key).unwrap()["oneOf"][0], direct);
    assert_eq!(
        media.pointer(key).unwrap()["oneOf"][1]["required"],
        json!(["path"])
    );

    for method in ["import_preview", "import_commit"] {
        let mut import = json!({"name":method,"description":"Import.",
            "inputSchema":{"properties":{"staged_upload":{"type":"string"}},
            "required":["project_id","staged_upload","source_format"]}});
        describe_project_files(&mut import, true);
        let schema = &import["inputSchema"];
        assert_eq!(schema["properties"]["staged_upload"]["type"], "string");
        assert_eq!(schema["properties"]["path"]["type"], "string");
        assert_eq!(schema["required"], json!(["project_id", "source_format"]));
    }
}

#[test]
fn outside_scope_preserves_code_and_gives_a_safe_recovery_step() {
    for code in [
        "SOURCE_PATH_OUTSIDE_SCOPE",
        "SOURCE_CHANGED",
        "FILE_ACCESS_REQUIRED",
    ] {
        let error = attachment_stage_failure(io::Error::other(code));
        let reply = failure_reply(json!(1), error);
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["error"]["code"], code);
        assert_eq!(
            reply["result"]["content"][0]["text"],
            data["error"]["message"]
        );
        assert_eq!(
            data["error"]["details"]["report_max_bytes"].is_number(),
            code == "SOURCE_PATH_OUTSIDE_SCOPE"
        );
        assert!(data.get("command_id").is_none());
    }
}

#[test]
fn local_asset_only_accepts_owned_path_selectors() {
    let input = json!({"project_id":"project","task_id":"task","source":{"kind":"workspace_file","path":"release.txt"}});
    let parsed = LocalInput::new(Asset::Attachment, input.as_object().unwrap().clone()).ok().unwrap();
    assert!(parsed.staged_arguments(Asset::Attachment, Digest::hash(b""), "upload").get("source").is_none());
    for extra in [
        json!({"path":"other.txt"}), json!({"mode":"external_reference"}),
        json!({"staged_upload":"unavailable"}), json!({"expected_revision":-1}),
        json!({"source":{"path":"release.txt"}}), json!({"source":{"kind":null,"path":"release.txt"}}),
        json!({"source":{"kind":"other","path":"release.txt"}}), json!({"source":{"path":"release.txt","authority":"other"}}),
    ] {
        let mut bad = input.as_object().unwrap().clone();
        bad.extend(extra.as_object().unwrap().clone());
        assert!(LocalInput::new(Asset::Attachment, bad).is_err());
    }
}
