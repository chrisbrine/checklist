use super::work_support::{claim_authority, data, worker_intent};
use crate::{
    assembly::{Assembly, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store::identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn independent_pass_input(
    server: &Assembly,
    reviewer: &Credentials,
    ticket: &str,
    review_request: &str,
    manifest: &str,
    claim: &Value,
) -> Value {
    let evidence = inspect_review_evidence(server, reviewer, claim).await;
    let ctx = format!("/v1/projects/{PROJECT}/review-requests/{review_request}/context");
    let (_, context) = json_response(
        server.get_query(
            &ctx,
            reviewer,
            &[
                ("task_id", ticket),
                ("target_manifest_id", manifest),
                ("gate", "review"),
            ],
        ),
        StatusCode::OK,
    )
    .await;
    let contract = &context["data"]["review_contract"];
    let satisfied = |family| {
        contract[family]
            .as_array()
            .expect("pinned review requirements")
            .iter()
            .map(|row| {
                json!({"requirement_id":row["id"],"result":"pass",
            "rationale":"The exact synthetic bytes were inspected.","evidence_refs":[evidence]})
            })
            .collect::<Vec<_>>()
    };
    let mut verdict = claim_authority(claim);
    verdict["review_request_id"] = json!(review_request);
    verdict["target_manifest_id"] = json!(manifest);
    verdict["gate"] = json!("review");
    verdict["verdict"] = json!("pass");
    verdict["checks"] = json!([]);
    verdict["review_assessment"] = json!({"contract_sha256":contract["sha256"],"target_manifest_id":manifest,
        "acceptance":satisfied("acceptance"),"project_requirements":satisfied("project_requirements"),
        "evidence_refs":[evidence],"instruction_coverage":contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed":true,"additional_requirements":[]});
    verdict
}

async fn inspect_review_evidence(
    server: &Assembly,
    reviewer: &Credentials,
    claim: &Value,
) -> Value {
    const BODY: &str = "Reviewed the exact staged bytes and the required project contract.";
    let mut report = claim_authority(claim);
    report["title"] = json!("Fixture inspection");
    report["body"] = json!(BODY);
    let report = data(
        worker_intent(server, reviewer, "review_evidence_add", &report).await,
        "server stores and binds exact report bytes",
    )
    .await;
    let report_id = report["id"].as_str().expect("verified report artifact");
    let report_sha = checklist_domain::identity::Digest::hash(BODY.as_bytes()).to_string();
    assert_eq!(report["sha256"], report_sha);
    let lease = data(
        server
            .owner_command(
                "attachment_read",
                Some(PROJECT),
                &json!({
                    "attachment_id":report_id,"representation":"original",
                }),
            )
            .await,
        "authorized report download lease",
    )
    .await;
    let served = send(server.transfer(reqwest::Method::GET, &lease["transfer"])).await;
    assert!(
        served.status().is_success(),
        "serve inspected bytes through the real edge"
    );
    assert_eq!(served.bytes().await.unwrap().as_ref(), BODY.as_bytes());
    json!({"artifact_id":report_id,"sha256":report_sha})
}
