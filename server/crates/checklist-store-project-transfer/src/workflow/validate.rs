use super::epic;
use checklist_domain::{
    identity::identifier_valid,
    project_transfer::{Method, is_digest, string},
};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::Value;

pub fn validate(method: Method, project: &str, args: &Value) -> Result<(), Fault> {
    let fields = allowed_fields(method);
    let invalid = !identifier_valid(project)
        || args
            .as_object()
            .is_none_or(|object| object.keys().any(|field| !fields.contains(&field.as_str())));
    if invalid {
        return Err(Error::InvalidInput.into());
    }
    if matches!(method, Method::Preview | Method::Commit) {
        epic::check_epic_arg(args)?;
        if string(&args["source_format"], 100).is_none()
            || string(&args["source_namespace"], 500).is_none()
            || !args["staged_upload"].as_str().is_some_and(opaque)
        {
            return Err(Error::InvalidInput.into());
        }
    }
    validate_method_fields(method, args)
}

fn allowed_fields(method: Method) -> &'static [&'static str] {
    match method {
        Method::Preview => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
        ],
        Method::Commit => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
            "expected_revision",
            "preview_digest",
        ],
        Method::Rollback => &["receipt_id", "expected_revision"],
        Method::Receipt => &["receipt_id"],
        Method::Export => &[],
    }
}

fn validate_method_fields(method: Method, args: &Value) -> Result<(), Fault> {
    if matches!(method, Method::Commit | Method::Rollback)
        && args["expected_revision"]
            .as_i64()
            .is_none_or(|revision| revision <= 0)
    {
        return Err(Error::InvalidInput.into());
    }
    if matches!(method, Method::Receipt | Method::Rollback)
        && !args["receipt_id"].as_str().is_some_and(identifier_valid)
    {
        return Err(Error::InvalidInput.into());
    }
    if method == Method::Commit && !args["preview_digest"].as_str().is_some_and(is_digest) {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
}

fn opaque(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !matches!(value, "." | "..")
}
