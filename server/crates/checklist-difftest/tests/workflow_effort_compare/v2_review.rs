use super::{
    board::WORKFLOW_REVIEW_BODY,
    client::AgentClient,
    metrics::WorkflowRun,
    v2_worker::{Rec, V2Submitted},
};
use serde_json::{Value, json};

pub(super) async fn run_review_v2(
    rev: &mut AgentClient,
    proj: &str,
    sub: &V2Submitted,
) -> (bool, bool, WorkflowRun) {
    let mut r = Rec::new(rev);
    let my_args = json!({"project_id": proj, "include_suggestions": false});
    let view = r.call("my_work_review", "my_work", my_args).await;
    let item = view["eligible_reviews"]
        .as_array()
        .expect("eligible_reviews")
        .iter()
        .find(|row| row["review_request_id"] == sub.review_request_id)
        .unwrap_or_else(|| panic!("missing review request in my_work: {view}"));
    let c_args = item["next_action"]["arguments"].clone();
    let claim = r.call("work_claim_review", "work_claim", c_args).await["data"].clone();
    let ev_args = json!({
        "project_id": proj, "attempt_id": claim["id"], "claim_token": claim["claim_token"],
        "title": "Synthetic independent review evidence", "body": WORKFLOW_REVIEW_BODY,
    });
    let ev = r.tool("review_evidence_add", ev_args).await;
    let p_args = json!({"project_id": proj, "task_id": sub.task_id});
    let prep = r.tool("review_prepare_assessment", p_args).await;
    let filled = fill_review_draft(proj, &prep["draft_review"], &claim, &ev["data"]);
    let mutated = r
        .validate_read_only("work_validate_review", proj, "review_record", &filled)
        .await;
    let rec = r.call("review_record_pass", "review_record", filled).await;
    let done = rec["data"]["verdict"] == "pass" && rec["data"]["completion"]["completed"] == true;
    assert!(done, "review_v2 must complete ticket to Done: {rec}");
    (mutated, done, r.finish("review_v2", "review", "reviewer"))
}

fn fill_review_draft(proj: &str, template: &Value, claim: &Value, ev: &Value) -> Value {
    let cited = json!([{"artifact_id": ev["id"], "sha256": ev["sha256"]}]);
    let mut draft = template.clone();
    draft["project_id"] = json!(proj);
    draft["claim_token"] = claim["claim_token"].clone();
    draft["verdict"] = json!("pass");
    draft["final_report"] = json!("Synthetic v2 independent review passed all criteria.");
    draft["checks"] = json!([]);
    draft["findings"] = json!([]);
    draft["inspected_images"] = json!([]);
    let assess = &mut draft["review_assessment"];
    assess["evidence_refs"] = cited.clone();
    assess["all_applicable_project_requirements_assessed"] = json!(true);
    assess["additional_requirements"] = json!([]);
    for key in ["acceptance", "project_requirements"] {
        for row in assess[key].as_array_mut().into_iter().flatten() {
            row["result"] = json!("pass");
            row["rationale"] = json!("Synthetic v2 verification confirmed requirement.");
            row["evidence_refs"] = cited.clone();
        }
    }
    draft
}
