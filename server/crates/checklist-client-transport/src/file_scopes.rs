use crate::{
    Error,
    command::{Admission, COMMAND_ADMISSION},
    mcp::request_body,
    source::{FileScopeCommand, SourceCapture},
};
use checklist_domain::{
    authority::{FILE_SCOPE_PROOF_META, RequestedFile},
    json_input::mcp::MAX_MCP_REQUEST_BYTES,
};
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio::time::{Instant, timeout_at};

pub fn add_metadata(
    id: &Value,
    params: &mut Value,
    admission: &Admission,
    proof: Option<&Value>,
) -> Result<bool, Error> {
    params["_meta"][COMMAND_ADMISSION] = serde_json::json!(admission.proof());
    let Some(proof) = proof else {
        return Ok(true);
    };
    params["_meta"][FILE_SCOPE_PROOF_META] = proof.clone();
    let body = request_body(id, "tools/call", params)?;
    let bytes = serde_json::to_vec(&body).map_err(|_| Error::Invalid("invalid MCP scope proof"))?;
    Ok(bytes.len() <= MAX_MCP_REQUEST_BYTES)
}

pub async fn prepare(
    (method, mut arguments): (&str, Map<String, Value>),
    admission: &mut Admission,
    source: Option<&Arc<dyn SourceCapture>>,
    mut files: Vec<RequestedFile>,
    deadline: Instant,
) -> Result<Option<Value>, &'static str> {
    if method == "batch_claim" && source.is_some() {
        files = admission
            .frozen_file_scopes
            .take()
            .ok_or("FILE_ACCESS_REQUIRED")?;
    }
    if files.is_empty() {
        return Ok(None);
    }
    let source = source.cloned().ok_or("FILE_ACCESS_REQUIRED")?;
    let project = arguments.remove("project_id").ok_or("INVALID_INPUT")?;
    let project = project.as_str().ok_or("INVALID_INPUT")?.to_owned();
    let method = method.to_owned();
    let command = admission.command_id;
    let binding = admission
        .file_scope_binding
        .clone()
        .ok_or("FILE_ACCESS_REQUIRED")?;
    let admission = admission.proof().to_owned();
    let result = timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            source.prove_file_scopes(
                FileScopeCommand {
                    method: &method,
                    project: &project,
                    command,
                    admission: &admission,
                    arguments: &arguments,
                    binding: &binding,
                    deadline,
                },
                &files,
            )
        }),
    )
    .await;
    let Ok(Ok(Ok(proof))) = result else {
        return Err("FILE_ACCESS_REQUIRED");
    };
    Ok(Some(
        serde_json::to_value(proof).map_err(|_| "FILE_ACCESS_REQUIRED")?,
    ))
}

pub fn requested(
    method: &str,
    args: &Map<String, Value>,
) -> Result<Vec<RequestedFile>, &'static str> {
    match method {
        "batch_prepare" => args
            .get("tasks")
            .and_then(Value::as_array)
            .ok_or("INVALID_INPUT")?
            .iter()
            .filter_map(|task| task.get("file_scopes"))
            .try_fold(Vec::new(), |mut files, value| {
                files.extend(RequestedFile::parse_list(value)?);
                Ok(files)
            }),
        "batch_claim" => Ok(Vec::new()),
        _ => args
            .get("file_scopes")
            .map_or_else(|| Ok(Vec::new()), RequestedFile::parse_list),
    }
}

#[test]
fn file_scope_wire_budget_includes_resolved_paths() {
    use checklist_domain::authority::{FILE_SCOPE_LIMIT, PATH_BYTE_LIMIT};
    use serde_json::json;

    let admission: Admission = serde_json::from_value(json!({
        "command_id":uuid::Uuid::new_v4(),"command_admission":"v1.fixture",
    }))
    .unwrap();
    let path = "a".repeat(PATH_BYTE_LIMIT);
    let files = vec![json!({"path":path,"access":"write"}); FILE_SCOPE_LIMIT];
    let resolved =
        vec![json!({"canonical_key":path,"declared_path":path,"access":"write"}); FILE_SCOPE_LIMIT];
    let mut params = json!({"name":"work_claim","arguments":{"file_scopes":files}});
    let proof = json!({"report":{"files":resolved}});
    assert!(add_metadata(&json!(1), &mut params, &admission, Some(&proof)).unwrap());

    let proof = json!("a".repeat(MAX_MCP_REQUEST_BYTES));
    assert!(!add_metadata(&json!(1), &mut params, &admission, Some(&proof)).unwrap());
}
