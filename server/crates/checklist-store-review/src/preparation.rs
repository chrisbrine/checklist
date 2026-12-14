//! Copyable handoff for an exact, unclaimed independent review request.

use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub fn required_field<'a>(args: &'a Value, field: &str) -> Result<&'a str, ReadError> {
    args[field].as_str().ok_or_else(|| {
        ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": field, "expected": "required field"}),
        )
    })
}

pub async fn open_requests(
    db: &mut PgConnection,
    project: &str,
    ticket: &Value,
) -> Result<Vec<Value>, ReadError> {
    if ticket["purged"] == true {
        return Ok(Vec::new());
    }
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
            'id', id, 'review_request_id', id,
            'manifest_id', manifest_id, 'target_manifest_id', manifest_id,
            'gate', gate, 'state', state, 'revision', revision, 'created_at', created_at
         )
         FROM checklist.review_requests
         WHERE project_id=$1 AND task_id=$2 AND closed_at IS NULL
           AND state IN ('queued','active','claimed','blocked','evidence_requested','human_pending')
         ORDER BY created_at, id LIMIT 100",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await
    .map_err(Error::from)?;
    Ok(rows)
}

pub fn prepare_review_reply(
    mut result: Value,
    args: &Value,
) -> std::result::Result<Value, ReadError> {
    let request = &result["review_request"];
    let ticket = &result["task"];
    let provider = super::validation::text(&args["provider"], 40).map_err(|_| {
        ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "provider", "expected": "non-empty provider name"}),
        )
    })?;
    if args
        .get("expected_revision")
        .is_some_and(|revision| revision != &request["revision"])
    {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({
                "field": "expected_revision",
                "target": "review_request",
                "current_revision": request["revision"],
            }),
        )
        .into());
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
    let instruction = review_instruction(provider, &target);
    result["provider"] = json!(provider);
    result["mode"] = json!("copy_instruction");
    result["instruction"] = json!(instruction);
    result["review_instruction"] = json!(instruction);
    result["launch_available"] = json!(false);
    result["session_connected"] = json!(false);
    result["claim_acquired"] = json!(false);
    Ok(result)
}

fn review_instruction(provider: &str, target: &Value) -> String {
    format!(
        "Open a fresh enrolled {provider} conversation for an independent non-contributor. \
         Read review_context with {target}. Claim the exact request with work_claim \
         (omit command_id on a fresh MCP write so the broker obtains a server-issued ID; if a \
         reply is lost, check command_status and reuse the original command_id only with \
         identical arguments), then refresh its context and review contract. Copying this \
         instruction starts no session, binds no folder, and acquires no claim."
    )
}

pub async fn task_context_extras(
    db: &mut PgConnection,
    project: &str,
    ticket: &Value,
) -> Result<(Vec<Value>, Value), ReadError> {
    let task = required_field(ticket, "id")?;
    let requests = open_requests(db, project, ticket).await?;
    let measures = super::evidence_measures::read(db, project, task).await?;
    Ok((requests, measures))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        json!({
            "review_request": {"id": "req", "project_id": "p", "task_id": "t", "manifest_id": "m", "gate": "review", "state": "queued", "revision": 1},
            "task": {"active_attempt_id": null, "active_verification_request_id": null},
            "review_contract": {"review_policy": {"allowed_providers": ["codex"], "roles": {"reviewer": {"providers": ["codex"]}}}}
        })
    }

    #[test]
    fn missing_or_empty_provider_returns_field_detail() {
        for args in [
            json!({}),
            json!({"provider": ""}),
            json!({"provider": "   "}),
        ] {
            let err = prepare_review_reply(fixture(), &args).unwrap_err();
            assert!(
                matches!(err, ReadError::Rule("INVALID_INPUT", ref details)
                    if details["field"] == "provider" && details["expected"].is_string()),
                "{args}: {err:?}"
            );
        }
    }

    #[test]
    fn revision_conflict_names_review_request_target_and_current_revision() {
        let err = prepare_review_reply(
            fixture(),
            &json!({"provider": "codex", "expected_revision": 4}),
        )
        .unwrap_err();
        assert!(
            matches!(err, ReadError::Rule("REVISION_CONFLICT", ref details)
                if details["field"] == "expected_revision"
                    && details["target"] == "review_request"
                    && details["current_revision"] == 1),
            "{err:?}"
        );
    }

    #[test]
    fn prepared_review_instruction_omits_command_id_and_separates_copy_from_running_claim() {
        let reply = prepare_review_reply(
            fixture(),
            &json!({"provider": "codex", "expected_revision": 1}),
        )
        .unwrap();
        let instruction = reply["instruction"].as_str().unwrap();
        assert!(
            instruction.contains("omit command_id on a fresh MCP write"),
            "{instruction}"
        );
        assert!(instruction.contains("command_status"), "{instruction}");
        assert!(instruction.contains("identical arguments"), "{instruction}");
        assert!(
            instruction.contains("starts no session, binds no folder, and acquires no claim"),
            "{instruction}"
        );
        assert!(!instruction.contains("fresh UUID"), "{instruction}");
        assert_eq!(reply["launch_available"], false);
        assert_eq!(reply["session_connected"], false);
        assert_eq!(reply["claim_acquired"], false);
    }
}
