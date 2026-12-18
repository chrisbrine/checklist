//! Live isolated-server execution of handoff and submission examples for CL-662.

use super::{
    catalog::CatalogSnapshot,
    examples_review::run_review_examples,
    harness::{SkillCatalogEnv, TASK_HANDOFF, TASK_REVIEW},
};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) async fn run(env: &SkillCatalogEnv, catalog: &CatalogSnapshot) {
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    run_handoff_example(env, &mut mcp_a, &mut mcp_b).await;
    let (manifest_id, rr_id) = run_submission_example(env, &mut mcp_a).await;
    run_review_examples(env, &mut mcp_a, &mut mcp_b, (&manifest_id, &rr_id), catalog).await;
}

async fn claim_impl_ticket(
    env: &SkillCatalogEnv,
    mcp: &mut Mcp,
    task_id: &str,
) -> (String, String) {
    let task = env
        .ok(
            mcp,
            "task_get",
            json!({"project_id": PROJECT, "task_id": task_id}),
        )
        .await;
    let claim = env
        .ok(
            mcp,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": task_id, "phase": "implementation",
                "expected_revision": task["revision"]
            }),
        )
        .await["data"]
        .clone();
    (
        claim["id"].as_str().unwrap().to_owned(),
        claim["claim_token"].as_str().unwrap().to_owned(),
    )
}

/// (f) Handoff: `work_handoff_prepare` -> `work_handoff_offer` -> `work_handoff_accept`.
async fn run_handoff_example(env: &SkillCatalogEnv, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (att_id, tok) = claim_impl_ticket(env, mcp_a, TASK_HANDOFF).await;
    env.ok(
        mcp_a,
        "work_checkpoint",
        json!({
            "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
            "progress": "Prepared parser change for handoff",
            "next_step": "Finish verification", "next_responsible_role": "implementer"
        }),
    )
    .await;
    offer_and_accept_handoff(env, mcp_a, mcp_b, (&att_id, &tok)).await;
}

async fn offer_and_accept_handoff(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    (att_id, tok): (&str, &str),
) {
    let prep = env
        .ok(
            mcp_a,
            "work_handoff_prepare",
            json!({
                "project_id": PROJECT, "task_id": TASK_HANDOFF,
                "target_session_id": env.worker_b.issuer_id
            }),
        )
        .await;
    assert_eq!(prep["preview_only"], true, "{prep}");
    assert_eq!(prep["transfer_scope"], "ticket_authority", "{prep}");
    assert!(
        !prep.to_string().contains(tok),
        "handoff prepare must never leak claim_token"
    );

    let cur_rev = env
        .ok(
            mcp_a,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_HANDOFF}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    let offer = env
        .ok(
            mcp_a,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
                "expected_revision": cur_rev,
                "expected_attempt_revision": prep["revalidation"]["expected_attempt_revision"],
                "expected_target_generation": prep["revalidation"]["expected_target_generation"],
                "target_session_id": env.worker_b.issuer_id,
                "summary": "Transferring P36-3 after checkpoint"
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(offer["transfer_kind"], "proposed_transfer", "{offer}");

    let accepted = env
        .ok(
            mcp_b,
            "work_handoff_accept",
            json!({"project_id": PROJECT, "offer_id": offer["id"]}),
        )
        .await["data"]
        .clone();
    assert_eq!(accepted["transfer_kind"], "accepted_transfer", "{accepted}");
}

/// (g) Submission: `work_submit_prepare` -> `work_validate` (zero mutation) -> `work_submit`.
async fn run_submission_example(env: &SkillCatalogEnv, mcp_a: &mut Mcp) -> (String, String) {
    let payload = claim_and_prepare_submission(env, mcp_a).await;
    validate_zero_mutation_and_submit(env, mcp_a, payload).await
}

async fn claim_and_prepare_submission(env: &SkillCatalogEnv, mcp_a: &mut Mcp) -> Value {
    let (att_id, tok) = claim_impl_ticket(env, mcp_a, TASK_REVIEW).await;
    let (art_id, art_sha) = env
        .upload_attachment(
            &env.worker_a,
            mcp_a,
            TASK_REVIEW,
            "report.txt",
            b"Pass 36 evidence\n",
        )
        .await;
    let prep = env
        .ok(
            mcp_a,
            "work_submit_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_REVIEW}),
        )
        .await;
    assert_eq!(prep["read_only"], true, "{prep}");
    assert_eq!(prep["submission_effect"], false, "{prep}");
    assert_eq!(prep["claim_token_omitted"], true, "{prep}");
    build_submission_payload(env, mcp_a, (&att_id, &tok), (&art_id, &art_sha)).await
}

async fn build_submission_payload(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    (att_id, tok): (&str, &str),
    (art_id, art_sha): (&str, &str),
) -> Value {
    let ctx = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_REVIEW}),
        )
        .await;
    json!({
        "attempt_id": att_id, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"],
        "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {
            "kind": "artifact",
            "artifact_refs": [{"artifact_id": art_id, "sha256": art_sha}],
            "checks": [{"name": "p36_check", "result": "passed"}]
        },
        "acceptance_evidence": [{
            "item": 0,
            "evidence_refs": [{"kind": "attachment", "attachment_id": art_id, "sha256": art_sha}]
        }]
    })
}

async fn validate_zero_mutation_and_submit(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    mut payload: Value,
) -> (String, String) {
    let before_manifests: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.manifests")
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap();
    let validated = env
        .ok(
            mcp_a,
            "work_validate",
            json!({"project_id": PROJECT, "operation": "work_submit", "payload": payload}),
        )
        .await;
    assert_eq!(validated["valid"], true, "{validated}");
    assert_eq!(validated["mutates_state"], false, "{validated}");
    let after_manifests: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.manifests")
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        before_manifests, after_manifests,
        "work_validate must mutate zero rows"
    );

    payload["project_id"] = json!(PROJECT);
    let submitted = env.ok(mcp_a, "work_submit", payload).await["data"].clone();
    (
        submitted["manifest_id"].as_str().unwrap().to_owned(),
        submitted["review_request_ids"][0]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}
