//! Copyable handoff for an exact, unclaimed independent review request.

use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};

pub fn prepare_review_reply(
    mut result: Value,
    args: &Value,
) -> std::result::Result<Value, ReadError> {
    let request = &result["review_request"];
    let ticket = &result["task"];
    let provider = super::validation::text(&args["provider"], 40).map_err(Fault::code)?;
    if args
        .get("expected_revision")
        .is_some_and(|revision| revision != &request["revision"])
    {
        return Err(Fault::code("REVISION_CONFLICT").into());
    }
    if request["state"] != "queued"
        || !ticket["active_attempt_id"].is_null()
        || !ticket["active_verification_request_id"].is_null()
    {
        return Err(Fault::code("REVIEW_ALREADY_ACTIVE").into());
    }
    let policy = &result["review_contract"]["review_policy"];
    let allowed = [
        &policy["allowed_providers"],
        &policy["roles"]["reviewer"]["providers"],
    ];
    if !allowed.into_iter().all(|list| {
        list.as_array()
            .is_some_and(|providers| providers.iter().any(|value| value == provider))
    }) {
        return Err(Fault::code("POLICY_DENIED").into());
    }

    let target = json!({"project_id":request["project_id"],"task_id":request["task_id"],
        "review_request_id":request["id"],"target_manifest_id":request["manifest_id"],"gate":request["gate"]});
    let instruction = format!(
        "Open a fresh enrolled {provider} conversation for an independent non-contributor. Read review_context with {target}. Claim the exact request before reviewing, then refresh its context and review contract."
    );
    result["provider"] = json!(provider);
    result["mode"] = json!("copy_instruction");
    result["instruction"] = json!(instruction);
    result["review_instruction"] = json!(instruction);
    result["launch_available"] = json!(false);
    result["session_connected"] = json!(false);
    result["claim_acquired"] = json!(false);
    Ok(result)
}
