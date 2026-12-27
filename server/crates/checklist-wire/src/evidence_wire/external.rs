use serde_json::{Value, json};

pub(super) const REPORT_LIMIT: usize = 64 * 1024;
const MANAGED_LIMIT_BYTES: u64 = 500 * 1024 * 1024;
pub(super) const REPORT_HELP: &str = "For your own non-secret UTF-8 report (1–65536 bytes), omit path and supply source={\"kind\":\"report_text\",\"text\":\"…\"}, name and expected_sha256 of the exact bytes, including final newlines. Use managed mode. Keep the original until the managed receipt matches.";
const MODE_NO_WS_HELP: &str = " Without verified host workspace access, workers use managed mode only (up to 500 MiB per file; UTF-8 report_text up to 65,536 bytes).";
const MODE_WS_HELP: &str = " Supported modes: managed (default, uploaded copy up to 500 MiB from the approved workspace or attempt evidence_dir via source={\"kind\":\"attempt_evidence\",\"task_id\":\"…\",\"attempt_id\":\"…\",\"path\":\"…\"}, or report_text up to 65,536 UTF-8 bytes) and external_reference (authorized regular single-link workspace file only, no 500 MiB copy limit; requires verified workspace scope and exact content at inspection; Checklist cleanup never removes external originals). Keep temporary files in scratch_dir and move cited files into evidence_dir before attaching; retire originals to Trash only after verified upload.";
const CHECKER_HELP: &str = " The checker must upload its own report with the full build ID in description for check-runner evidence.";

/// Tools whose definitions `describe_attachment` and `describe_project_files` adapt
/// to a broker's workspace access.
pub const WORKSPACE_ADAPTED: [&str; 4] = [
    "attachment_add",
    "import_commit",
    "import_preview",
    "media_intake_preview",
];

pub fn describe_attachment(tool: &mut Value, has_workspace: bool) {
    if tool["name"] != "attachment_add" || tool["annotations"]["readOnlyHint"] == true {
        return;
    }
    if tool["inputSchema"]["properties"]["mode"].is_object() {
        if has_workspace {
            tool["inputSchema"]["properties"]["mode"]["enum"] =
                json!(["managed", "external_reference"]);
            tool["inputSchema"]["properties"]["mode"]["default"] = json!("managed");
        } else {
            tool["inputSchema"]["properties"]["mode"]["enum"] = json!(["managed"]);
        }
    }
    let Some(Value::String(description)) = tool.get_mut("description") else {
        return;
    };
    if !has_workspace {
        description.push_str(MODE_NO_WS_HELP);
        description.push(' ');
        description.push_str(REPORT_HELP);
        return;
    }
    description.push_str(MODE_WS_HELP);
    description.push(' ');
    description.push_str(REPORT_HELP);
    description.push_str(CHECKER_HELP);
}

/// Expose workspace selectors only on a broker with verified local file access.
pub fn describe_project_files(tool: &mut Value, has_workspace: bool) {
    if !has_workspace || tool["annotations"]["readOnlyHint"] == true {
        return;
    }
    let hint = match tool["name"].as_str() {
        Some("media_intake_preview") => {
            let items = &mut tool["inputSchema"]["properties"]["sources"]["items"];
            if !items.is_object() || !items["properties"]["object_id"].is_object() {
                return;
            }
            let workspace = json!({
                "type":"object","additionalProperties":false,"required":["path"],
                "properties":{"path":workspace_path(),"columns":items["properties"]["columns"]}
            });
            *items = json!({"oneOf":[items.clone(),workspace]});
            " For workspace files, supply sources with path and optional columns. The broker reads the round's ticket with media_round_get and uploads each verified file as a media upload (POST /v1/projects/{project_id}/uploads, kind=media; up to 500 MiB per file and 1 GiB per request)."
        }
        Some("import_preview" | "import_commit") => {
            let schema = &mut tool["inputSchema"];
            if !schema["properties"]["staged_upload"].is_object() {
                return;
            }
            schema["properties"]["path"] = workspace_path();
            if let Some(required) = schema["required"].as_array_mut() {
                required.retain(|field| field != "staged_upload");
            }
            " Give exactly one of path (a project document in your approved workspace) or staged_upload. Workspace staging requires import_preview."
        }
        _ => return,
    };
    if let Some(Value::String(description)) = tool.get_mut("description") {
        description.push_str(hint);
    }
}

fn workspace_path() -> Value {
    json!({"type":"string","minLength":1,"maxLength":4000})
}

pub fn stage_refusal_detail(code: &str) -> Option<(&'static str, String, Value)> {
    match code {
        "SOURCE_PATH_OUTSIDE_SCOPE" => Some((
            "SOURCE_PATH_OUTSIDE_SCOPE",
            format!("No upload started. Use a regular file under the approved workspace or attempt evidence_dir without symlinks or parent traversal. {REPORT_HELP}"),
            json!({"reason":"workspace_path_required","report_max_bytes":REPORT_LIMIT}),
        )),
        "SCRATCH_EVIDENCE_REFUSED" => Some((
            "SCRATCH_EVIDENCE_REFUSED",
            "Move or write cited files into evidence_dir before attaching; scratch_dir holds temporary files only.".into(),
            json!({"reason":"scratch_dir_not_attachable"}),
        )),
        "FILE_TOO_LARGE" => Some((
            "FILE_TOO_LARGE",
            "File exceeds the 500 MiB (524,288,000 bytes) managed upload limit. For an authorized workspace file above the managed limit, use attachment_add with mode=\"external_reference\" and path (or source.kind=\"workspace_file\"); external originals are never removed by Checklist cleanup.".into(),
            json!({"reason":"exceeds_managed_limit","managed_upload_limit_bytes":MANAGED_LIMIT_BYTES,"external_reference_mode":"external_reference"}),
        )),
        _ => None,
    }
}

pub struct ExternalTarget {
    attachment_id: String,
    ws_id: String,
    root_fp: String,
    rel: String,
    expected_sha: String,
    expected_size: u64,
    offset: u64,
    length: u64,
}

impl ExternalTarget {
    pub fn from_data(data: &Value) -> Option<Self> {
        let wref = &data["workspace_reference"];
        Some(Self {
            attachment_id: data["id"].as_str()?.to_owned(),
            ws_id: wref["workspace_id"].as_str()?.to_owned(),
            root_fp: wref["root_fingerprint"].as_str()?.to_owned(),
            rel: wref["relative_path"].as_str()?.to_owned(),
            expected_sha: data["sha256"].as_str()?.to_owned(),
            expected_size: data["size"].as_u64()?,
            offset: data["offset"].as_u64().unwrap_or(0),
            length: data["length"].as_u64().unwrap_or(0),
        })
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub fn scope_mismatch_error(
        &self,
        workspace_id: &str,
        root_fp: &str,
    ) -> Option<(&'static str, &'static str, Value)> {
        if self.ws_id == workspace_id && self.root_fp == root_fp {
            return None;
        }
        Some((
            "SOURCE_PATH_OUTSIDE_SCOPE",
            "External reference belongs to a different workspace scope.",
            json!({"attachment_id": self.attachment_id, "reason": "workspace_scope_mismatch"}),
        ))
    }

    pub fn inspect_spec(&self) -> Value {
        json!({
            "relative_path": self.rel, "expected_size": self.expected_size,
            "expected_sha256": self.expected_sha, "offset": self.offset, "length": self.length,
        })
    }

    pub fn inspect_report_error(
        &self,
        report: &Value,
    ) -> Option<(&'static str, Option<&'static str>, Value)> {
        match report["status"].as_str() {
            Some("verified") => None,
            Some("missing") => Some((
                "EXTERNAL_REFERENCE_UNAVAILABLE",
                Some(
                    "External reference file is missing or unavailable on disk and cannot prove a review.",
                ),
                json!({"attachment_id": self.attachment_id, "relative_path": self.rel, "reason": "missing"}),
            )),
            Some("changed") => Some((
                "EXTERNAL_REFERENCE_CHANGED",
                Some(
                    "External reference bytes changed on disk since recording; changed bytes are not returned and cannot prove a review.",
                ),
                json!({
                    "attachment_id": self.attachment_id, "relative_path": self.rel,
                    "expected_sha256": self.expected_sha, "actual_sha256": report["actual_sha256"],
                    "expected_size": self.expected_size, "actual_size": report["actual_size"], "reason": "changed",
                }),
            )),
            _ => Some(("FILE_ACCESS_REQUIRED", None, Value::Null)),
        }
    }

    pub fn inspection_proof_input(&self, inspected_at: &str) -> String {
        format!(
            "checklist-extinspect-v1\0{}\0{}\0{}\0{}\0{}\0{}\0{inspected_at}",
            self.attachment_id,
            self.expected_sha,
            self.expected_size,
            self.ws_id,
            self.root_fp,
            self.rel,
        )
    }

    pub fn apply_verified(
        &self,
        data: &mut Value,
        content: Value,
        inspected_at: String,
        proof_digest: &str,
    ) {
        data["content"] = content;
        data["inspection_verified"] = json!(true);
        data["verified_scope"] = json!({"workspace_id": self.ws_id, "root_fingerprint": self.root_fp, "relative_path": self.rel});
        data["inspection_proof"] = json!({
            "attachment_id": self.attachment_id, "sha256": self.expected_sha, "size": self.expected_size,
            "workspace_id": self.ws_id, "root_fingerprint": self.root_fp, "relative_path": self.rel,
            "inspected_at": inspected_at, "proof_digest": proof_digest,
        });
    }
}

pub fn inline_utf8_content(text: String, length: u64, range_sha: &str) -> Value {
    json!({"encoding": "utf-8", "text": text, "length": length, "sha256": range_sha})
}

pub fn inline_base64_content(encoded: String, length: u64, range_sha: &str) -> Value {
    json!({"encoding": "base64", "base64": encoded, "length": length, "sha256": range_sha})
}

pub fn file_inspected_content(path: String, length: u64, range_sha: &str) -> Value {
    json!({"encoding": "file", "path": path, "length": length, "sha256": range_sha})
}
