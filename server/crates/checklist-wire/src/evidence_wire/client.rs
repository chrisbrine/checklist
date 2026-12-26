//! Pure client/broker wire builders for local assets, external references, and source capture.

pub use super::external::{
    ExternalTarget, file_inspected_content, inline_base64_content, inline_utf8_content,
};
use super::{AssetWireError, TICKET, invalid_field, only_fields};
use serde_json::{Map, Value, json};

// The file selection takes its own fields out before these lists are checked.
const ATTACHMENT: [&str; 10] = [
    "project_id",
    "task_id",
    "path",
    "source",
    "name",
    "mode",
    "description",
    "expected_sha256",
    "expected_revision",
    "command_id",
];
const ICON: [&str; 4] = ["project_id", "path", "expected_revision", "command_id"];

pub fn icon_header_valid(header: &[u8; 12]) -> bool {
    header.starts_with(b"\x89PNG\r\n\x1a\n")
        || header.starts_with(b"\xff\xd8")
        || (header.starts_with(b"RIFF") && &header[8..] == b"WEBP")
}

pub const SHA256: &str = "the SHA-256 of the exact bytes in 64 lowercase hexadecimal digits";

/// Check the arguments that stay after the file selection. `attachment` tells
/// `attachment_add` from `project_icon_import`, which takes no ticket.
pub fn validate_common_asset_args(
    args: &Map<String, Value>,
    attachment: bool,
    id_valid: fn(&str) -> bool,
) -> Result<(String, Option<String>), AssetWireError> {
    let id = |field: &str, expected: &str| {
        let id = args
            .get(field)
            .and_then(Value::as_str)
            .filter(|id| id_valid(id));
        id.map(str::to_owned)
            .ok_or_else(|| invalid_field(field, expected))
    };
    let project = id("project_id", "the enrolled project ID")?;
    let task = attachment.then(|| id("task_id", TICKET)).transpose()?;
    if args
        .get("expected_revision")
        .is_some_and(|v| v.as_i64().is_none_or(|n| n < 0))
    {
        return Err(invalid_field(
            "expected_revision",
            "a whole number of 0 or more",
        ));
    }
    if args
        .get("description")
        .is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 4000))
    {
        return Err(invalid_field("description", "text of at most 4,000 bytes"));
    }
    only_fields(
        "arguments",
        args,
        if attachment { &ATTACHMENT } else { &ICON },
    )?;
    Ok((project, task))
}

pub fn staged_asset_arguments(
    args: &Map<String, Value>,
    is_attachment: bool,
    name: &str,
    digest_hex: &str,
    upload: &str,
) -> Value {
    let mut out = args.clone();
    if is_attachment {
        out.insert("name".into(), json!(name));
        out.insert("expected_sha256".into(), json!(digest_hex));
    }
    out.insert("staged_upload".into(), json!(upload));
    Value::Object(out)
}

pub fn external_ref_arguments(
    args: &Map<String, Value>,
    name: &str,
    digest_hex: &str,
    workspace_reference: Value,
) -> Value {
    let mut out = args.clone();
    out.insert("mode".into(), json!("external_reference"));
    out.insert("name".into(), json!(name));
    out.insert("expected_sha256".into(), json!(digest_hex));
    out.insert("source".into(), workspace_reference);
    Value::Object(out)
}

/// Validate a staging reservation response shape. Returns `Err(true)` when the server
/// returned a typed receipt refusal and `Err(false)` when IDs are malformed.
pub fn check_reservation_shape<'a>(
    reserved: &'a Value,
    size: u64,
    digest_hex: &str,
    canonical_id: fn(&str) -> bool,
) -> Result<(&'a str, &'a str), bool> {
    let data = &reserved["data"];
    if reserved["command_outcome"] != "succeeded"
        || data["sha256"] != digest_hex
        || data["size"] != size
        || data["object_version"] != 1
        || data["state"] != "reserved"
    {
        return Err(true);
    }
    let [Some(upload), Some(object)] =
        ["upload_id", "object_id"].map(|key| data[key].as_str().filter(|id| canonical_id(id)))
    else {
        return Err(false);
    };
    Ok((upload, object))
}

pub fn format_utc_rfc3339(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = (yoe as i64) + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn is_valid_tool_call_rpc(request: &Value) -> bool {
    let id = &request["id"];
    request["jsonrpc"] == "2.0"
        && (id.is_string() || id.is_i64() || id.is_u64())
        && request["params"].get("_meta").is_none_or(Value::is_object)
}

pub fn is_external_ref_read(reply: &Value) -> bool {
    let sc = &reply["result"]["structuredContent"];
    reply["result"]["isError"] != true
        && sc["command_outcome"] == "succeeded"
        && sc["data"]["mode"] == "external_reference"
        && sc["data"]["representation"] == "original"
        && sc["data"]["workspace_reference"].is_object()
}

pub fn finish_external_inspection_reply(reply: &mut Value) {
    let text = reply["result"]["structuredContent"].to_string();
    reply["result"]["content"] = json!([{"type": "text", "text": text}]);
    reply["result"]["isError"] = json!(false);
}

pub fn extract_hashed_workspace_file(hashed: &Value) -> Option<(&str, u64, &str)> {
    Some((
        hashed["relative_path"].as_str()?,
        hashed["size"].as_u64()?,
        hashed["sha256"].as_str()?,
    ))
}

pub fn external_ref_proof_input(
    workspace_id: &str,
    root_fp: &str,
    relative: &str,
    size: u64,
    sha256: &str,
) -> String {
    format!("checklist-extref-v1\0{workspace_id}\0{root_fp}\0{relative}\0{size}\0{sha256}")
}

pub fn build_workspace_reference(
    (relative, size, sha256): (&str, u64, &str),
    (workspace_id, root_fp): (&str, &str),
    observed_at: String,
    evidence_class: &Value,
    proof_digest: &str,
) -> Value {
    json!({
        "kind": "workspace_reference", "relative_path": relative, "size": size, "sha256": sha256,
        "workspace_id": workspace_id, "root_fingerprint": root_fp,
        "observed_at": observed_at, "evidence_class": evidence_class, "proof_digest": proof_digest,
    })
}

pub fn valid_published_icon(published: &Value, upload: &str, object: &str, limit: u64) -> bool {
    published["upload_id"] == upload
        && published["object_id"] == object
        && published["object_version"] == 1
        && published["size"]
            .as_u64()
            .is_some_and(|size| (1..=limit).contains(&size))
}

pub fn is_evidence_workspace_tool(name: &str) -> bool {
    matches!(
        name,
        "work_claim" | "work_resume" | "work_takeover" | "work_handoff_accept"
    )
}

pub fn extract_evidence_workspace_target(reply: &Value) -> Option<(String, Option<String>)> {
    if reply["result"]["isError"] == true {
        return None;
    }
    let sc = &reply["result"]["structuredContent"];
    let target = if sc["data"]["evidence_workspace"].is_object() {
        &sc["data"]["evidence_workspace"]
    } else if sc["evidence_workspace"].is_object() {
        &sc["evidence_workspace"]
    } else {
        return None;
    };
    let task_id = target["task_id"].as_str()?.to_owned();
    let attempt_id = target["attempt_id"].as_str().map(str::to_owned);
    Some((task_id, attempt_id))
}

pub fn apply_evidence_workspace_updates(reply: &mut Value, updates: Map<String, Value>) {
    let sc = &mut reply["result"]["structuredContent"];
    let target = if sc["data"]["evidence_workspace"].is_object() {
        &mut sc["data"]["evidence_workspace"]
    } else if sc["evidence_workspace"].is_object() {
        &mut sc["evidence_workspace"]
    } else {
        return;
    };
    if let Some(obj) = target.as_object_mut() {
        for (key, value) in updates {
            obj.insert(key, value);
        }
    }
    let text = sc.to_string();
    reply["result"]["content"] = json!([{"type": "text", "text": text}]);
}

pub fn is_remote_denial(reply: &Value, unauthorized_msg: &str, forbidden_msg: &str) -> bool {
    reply["result"]["structuredContent"]["error"]["code"] == "NOT_AUTHORIZED"
        || (reply["error"]["code"] == -32000
            && (reply["error"]["message"] == unauthorized_msg
                || reply["error"]["message"] == forbidden_msg))
}

pub fn validate_source_rpc(
    request: &Value,
    id: &Value,
    command_admission_key: &str,
) -> Result<(), (Option<i64>, &'static str)> {
    let params = &request["params"];
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err((Some(-32600), "Invalid Request"));
    }
    if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
        return Err((Some(-32602), "Invalid params"));
    }
    if params["_meta"].get(command_admission_key).is_some() {
        return Err((None, "The broker supplies admission."));
    }
    Ok(())
}

pub fn build_source_registration_report(
    (task_id, attempt_id, ticket_rev, attempt_rev): (&str, &str, i64, i64),
    (workspace_id, root_fp): (&str, &str),
    (object_id, object_ver): (&str, i64),
    details: &Value,
) -> Value {
    let mut capture = details.clone();
    if let Some(obj) = capture.as_object_mut() {
        obj.remove("warnings");
    }
    json!({
        "task_id": task_id, "attempt_id": attempt_id, "ticket_revision": ticket_rev,
        "attempt_revision": attempt_rev, "workspace_id": workspace_id, "root_fingerprint": root_fp,
        "object_id": object_id, "object_version": object_ver, "capture": capture,
    })
}

pub fn attach_source_warnings(reply: &mut Value, upload_details: &Value) {
    if upload_details["warnings"]
        .as_array()
        .is_some_and(|w| !w.is_empty())
        && let Some(data) = reply["data"].as_object_mut()
    {
        data.insert("warnings".into(), upload_details["warnings"].clone());
    }
}
