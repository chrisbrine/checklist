use super::*;
#[path = "designation_grants.rs"]
mod designation_grants;
pub(super) use designation_grants::designation_questions;
use designation_grants::{
    assert_applied_answer_stays_confirmed, assert_designated_view, assert_designation_stays_narrow,
    assert_view_reads_without_locks, grant_designation, orchestrator_view,
};

pub(super) async fn assert_answer_designation_and_revocation(c: &Case) {
    let (request, answer, args) = grant_designation(c).await;
    assert_confirmation(c, &args).await;
    assert_designated_view(c).await;
    assert_designation_stays_narrow(c).await;
    assert_view_reads_without_locks(c).await;
    assert_applied_answer_stays_confirmed(c, &args).await;
    assert_eq!(
        c.owner(
            None,
            "checklist_orchestrator_set",
            json!({"action":"revoke","expected_revision":1})
        )
        .await
        .unwrap()["designation"],
        Value::Null
    );
    assert_eq!(orchestrator_view(c, OTHER).await, Value::Null, "revoked");
    assert_eq!(
        c.worker(OTHER, "orchestrator_designation_apply_answer", args)
            .await
            .unwrap_err(),
        "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
    );
    assert_eq!(
        c.worker_at(
            OTHER,
            OTHER_PROJECT,
            "orchestrator_designation_apply_answer",
            json!({
                "request_id":id(&request),"response_id":id(&answer["responses"][0])
            })
        )
        .await
        .unwrap_err(),
        "FORBIDDEN"
    );
}

async fn assert_confirmation(c: &Case, args: &Value) {
    let current = c
        .fixture
        .service
        .orchestrator_projection(&c.fixture.owner.access_token)
        .await
        .unwrap()
        .data;
    let designation = &current["designation"];
    assert_eq!(designation["home_project_id"], PROJECT);
    assert_eq!(
        designation["owner_confirmation"]["request_id"],
        args["request_id"]
    );
    assert_eq!(
        designation["owner_confirmation"]["response_id"],
        args["response_id"]
    );
    assert_eq!(designation["owner_confirmation"]["answer_text"], "Grant");
    assert_orchestrator_sample("current", &current);
}

const ORCHESTRATOR_CONTRACT: &str =
    include_str!("../../../../../contracts/checklist-orchestrator.schema.json");

/// Validate a real reply against one section of the orchestrator contract, then
/// print it for scripts/validate-wire-contracts.py.
pub(super) fn assert_orchestrator_sample(section: &str, data: &Value) {
    let contract: Value = serde_json::from_str(ORCHESTRATOR_CONTRACT).unwrap();
    let mut schema = contract["properties"][section].clone();
    schema["$defs"] = contract["$defs"].clone();
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    if let Err(error) = validator.validate(data) {
        panic!("checklist-orchestrator {section} reply breaks its contract: {error}: {data}");
    }
    println!(
        "CHECKLIST_SCHEMA_SAMPLE {}",
        json!({"contract":"checklist-orchestrator","section":section,"data":data})
    );
}
