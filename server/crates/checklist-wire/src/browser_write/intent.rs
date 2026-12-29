//! Shared canonical challenge-intent builders for owner HTTP write routes (CL-1034).

use super::{COMMAND_PREFIX, WriteInput, canonical_command_id};
use serde_json::{Map, Value, json};

/// Build the canonical `WriteInput` and JSON challenge request for one owner POST route.
/// Callers supply `auth_domain` for typed identity-domain endpoints (enrollments, host, grants).
pub fn build_challenge_request<F>(
    path: &str,
    method: &str,
    path_project: Option<&str>,
    input: &WriteInput,
    auth_domain: F,
) -> Option<(WriteInput, String)>
where
    F: FnOnce(&[&str], &str, &WriteInput) -> Option<(Option<String>, Value)>,
{
    let (project_id, args) =
        canonical_write_intent(path, method, path_project, input, auth_domain)?;
    let mut body = json!({"method": method, "args": args});
    if let Some(p) = project_id.as_ref() {
        body["project_id"] = json!(p);
    }
    if let Some(id) = input.command_id.as_ref() {
        body["command_id"] = json!(id);
    }
    let challenge_input = WriteInput {
        project_id,
        args,
        command_id: input.command_id.clone(),
    };
    Some((challenge_input, body.to_string()))
}

fn canonical_write_intent<F>(
    path: &str,
    method: &str,
    path_project: Option<&str>,
    input: &WriteInput,
    auth_domain: F,
) -> Option<(Option<String>, Value)>
where
    F: FnOnce(&[&str], &str, &WriteInput) -> Option<(Option<String>, Value)>,
{
    if path.starts_with(COMMAND_PREFIX) {
        return Some((input.project_id.clone(), input.args.clone()));
    }
    let parts: Vec<_> = path.split('/').collect();
    match method {
        "upload_reserve" => upload_reserve_intent(path_project, &input.args),
        "upload_commit" => upload_commit_intent(&parts, path_project, &input.args),
        "integration_credential_stage" | "integration_app_flow_start" => {
            input.project_id.is_none().then(|| (None, input.args.clone()))
        }
        "POST /v1/auth/issuers/{id}/revoke"
        | "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke"
        | "POST /v1/auth/container-workspaces/{id}/revoke" => {
            auth_revoke_intent(&parts, method, path_project, input)
        }
        _ => auth_domain(&parts, method, input),
    }
}

fn strip_upload_header_fields(project: &str, args: &Value) -> Option<Map<String, Value>> {
    let mut map = args.as_object().cloned()?;
    if let Some(cmd) = map.remove("command_id")
        && cmd.as_str().is_none()
    {
        return None;
    }
    if let Some(proj) = map.remove("project_id")
        && proj.as_str() != Some(project)
    {
        return None;
    }
    Some(map)
}

fn upload_reserve_intent(path_project: Option<&str>, args: &Value) -> Option<(Option<String>, Value)> {
    let project = path_project?;
    let map = strip_upload_header_fields(project, args)?;
    Some((Some(project.to_owned()), Value::Object(map)))
}

fn upload_commit_intent(
    parts: &[&str],
    path_project: Option<&str>,
    args: &Value,
) -> Option<(Option<String>, Value)> {
    let project = path_project?;
    let ["", "v1", "projects", _, "uploads", raw_upload, "commit"] = parts else {
        return None;
    };
    if !canonical_command_id(raw_upload) {
        return None;
    }
    let mut map = strip_upload_header_fields(project, args)?;
    if let Some(id) = map.remove("upload_id")
        && id.as_str() != Some(*raw_upload)
    {
        return None;
    }
    map.is_empty()
        .then(|| (Some(project.to_owned()), json!({"upload_id": raw_upload})))
}

fn auth_revoke_intent(
    parts: &[&str],
    method: &str,
    path_project: Option<&str>,
    input: &WriteInput,
) -> Option<(Option<String>, Value)> {
    match method {
        "POST /v1/auth/issuers/{id}/revoke" => {
            require_empty_args(input, false)?;
            let ["", "v1", "auth", "issuers", id, "revoke"] = parts else {
                return None;
            };
            Some((None, json!({"issuer_id": id})))
        }
        "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke" => {
            require_empty_args(input, true)?;
            let project = path_project?;
            let ["", "v1", "auth", "project-grants", _, id, "revoke"] = parts else {
                return None;
            };
            Some((
                Some(project.to_owned()),
                json!({"project_id": project, "issuer_id": id}),
            ))
        }
        "POST /v1/auth/container-workspaces/{id}/revoke" => {
            revoke_container_workspace_intent(parts, input)
        }
        _ => None,
    }
}

fn revoke_container_workspace_intent(
    parts: &[&str],
    input: &WriteInput,
) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "container-workspaces", root, "revoke"] = parts else {
        return None;
    };
    let map = input.args.as_object()?;
    let raw_project = (map.len() == 1)
        .then(|| map.get("project_id").and_then(Value::as_str))
        .flatten()?;
    if !canonical_command_id(raw_project)
        || input.project_id.as_deref().is_some_and(|p| p != raw_project)
    {
        return None;
    }
    Some((
        Some(raw_project.to_owned()),
        json!({"project_id": raw_project, "root_ref": root}),
    ))
}

fn require_empty_args(input: &WriteInput, allow_project: bool) -> Option<()> {
    let ok = (allow_project || input.project_id.is_none())
        && input.args.as_object().is_some_and(|m| m.is_empty());
    ok.then_some(())
}
