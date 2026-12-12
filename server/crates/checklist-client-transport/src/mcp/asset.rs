//! Native attachment selectors. A report is literal data, never a file selector.
use crate::source::failure::{CaptureFailure, refusal, stage_failure};
use serde_json::{Map, Value, json};
use std::io;

const REPORT_LIMIT: usize = 64 * 1024;
const REPORT_HELP: &str = "For your own non-secret UTF-8 report (1–65536 bytes), omit path and supply source={\"kind\":\"report_text\",\"text\":\"…\"}, name and expected_sha256 of the exact bytes, including final newlines. Use managed mode. Keep the original until the managed receipt matches.";

#[derive(Debug, PartialEq)]
pub enum AssetSource {
    Workspace(String),
    Report(String),
}

pub fn describe_attachment(tool: &mut Value, has_workspace: bool) {
    if !has_workspace
        || tool["name"] != "attachment_add"
        || tool["annotations"]["readOnlyHint"] == true
    {
        return;
    }
    let Some(Value::String(description)) = tool.get_mut("description") else {
        return;
    };
    description.push_str(
        " Managed uploads accept one regular, single-link file in the approved workspace. ",
    );
    description.push_str(REPORT_HELP);
    description.push_str(" The checker must upload its own report with the full build ID in description for check-runner evidence.");
}

pub fn attachment_stage_failure(error: io::Error) -> CaptureFailure {
    let failure = stage_failure(error);
    if !matches!(&failure, CaptureFailure::Refused(code) if code == "SOURCE_PATH_OUTSIDE_SCOPE") {
        return failure;
    }
    CaptureFailure::RefusedDetailed {
        code: "SOURCE_PATH_OUTSIDE_SCOPE".into(),
        message: format!(
            "No upload started. Use a regular file under the approved workspace without symlinks or parent traversal. {REPORT_HELP}"
        ),
        details: json!({"reason":"workspace_path_required","report_max_bytes":REPORT_LIMIT}),
    }
}

fn report_failure(code: &str) -> CaptureFailure {
    CaptureFailure::RefusedDetailed {
        code: code.into(),
        message: REPORT_HELP.into(),
        details: json!({"reason":"invalid_report","report_max_bytes":REPORT_LIMIT}),
    }
}

pub fn take_source(
    args: &mut Map<String, Value>,
    attachment: bool,
) -> Result<(AssetSource, String), CaptureFailure> {
    let path = args.remove("path");
    let source = args.remove("source");
    let selection = match (attachment, path, source) {
        (_, Some(Value::String(path)), None) => workspace(path)?,
        (true, None, Some(Value::Object(mut fields))) if fields.len() == 2 => {
            match fields.remove("kind").as_ref().and_then(Value::as_str) {
                Some("workspace_file") => workspace(string(fields.remove("path"))?)?,
                Some("report_text") => report(fields.remove("text"), args)?,
                _ => return Err(refusal("INVALID_INPUT")),
            }
        }
        _ => return Err(refusal("INVALID_INPUT")),
    };
    if args.remove("mode").is_some_and(|mode| mode != "managed") {
        return Err(refusal("FILE_ACCESS_REQUIRED"));
    }
    let name = take_name(args.remove("name"), &selection)?;
    Ok((selection, name))
}

fn take_name(name: Option<Value>, selection: &AssetSource) -> Result<String, CaptureFailure> {
    let name = match (name, selection) {
        (Some(Value::String(name)), _) => name,
        (None, AssetSource::Workspace(path)) => path.rsplit('/').next().unwrap_or("").into(),
        _ => return Err(refusal("INVALID_INPUT")),
    };
    if name.is_empty()
        || name.len() > 255
        || name.contains(['/', '\\', '%'])
        || name.chars().any(char::is_control)
    {
        return Err(refusal("INVALID_INPUT"));
    }
    Ok(name)
}

fn string(value: Option<Value>) -> Result<String, CaptureFailure> {
    match value {
        Some(Value::String(value)) => Ok(value),
        _ => Err(refusal("INVALID_INPUT")),
    }
}

fn workspace(path: String) -> Result<AssetSource, CaptureFailure> {
    if path.is_empty() || path.len() > 4000 || path.chars().any(char::is_control) {
        return Err(refusal("INVALID_INPUT"));
    }
    Ok(AssetSource::Workspace(path))
}

fn report(value: Option<Value>, args: &Map<String, Value>) -> Result<AssetSource, CaptureFailure> {
    let text = string(value).map_err(|_| report_failure("INVALID_INPUT"))?;
    if text.len() > REPORT_LIMIT {
        return Err(report_failure("FILE_TOO_LARGE"));
    }
    if text.is_empty()
        || text.contains('\0')
        || !args.contains_key("name")
        || !args.contains_key("expected_sha256")
    {
        return Err(report_failure("INVALID_INPUT"));
    }
    Ok(AssetSource::Report(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::failure::failure_reply;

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
                description.contains("report_text"),
                available && tool == "attachment_add"
            );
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
}
