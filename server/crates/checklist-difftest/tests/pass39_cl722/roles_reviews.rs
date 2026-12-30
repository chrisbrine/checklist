//! End-to-end PostgreSQL 19 + live MCP schema coverage for `active_reviews` and
//! single-role phase authorization (`worker`-only and `reviewer`-only) (CL-722).

use crate::suite_pass39_cl722::env::{Cl722Env, EPIC_A, TASK_A2};
use crate::suite_pass39_cl722::identity_fixture::PROJECT;
use crate::suite_pass39_cl722::schema::{
    ToolCatalog, missing_field_names, missing_source, validate_and_execute_my_work,
};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};

const REV_TASK: &str = "cl722-review-task";
const REV_MANIFEST: &str = "cl722-manifest";
const REV_REQ: &str = "cl722-rev-req";
const REV_CONV: &str = "cl722-reviewer-only";

pub(crate) async fn verify(env: &Cl722Env, mcp_worker_only: &mut Mcp, cat_worker: &ToolCatalog) {
    seed_review_target(env).await;
    verify_worker_only_cannot_claim_review(env, mcp_worker_only, cat_worker).await;

    let rev_creds = env.enroll_role_worker(REV_CONV, &["reviewer"]).await;
    let mut mcp_rev = env.mcp(&rev_creds);
    let cat_rev = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_rev).await);
    let claim_args = verify_reviewer_only_sees_review_not_impl(
        env,
        &mut mcp_rev,
        &cat_rev,
        &rev_creds.access_token,
    )
    .await;

    let claim = env.ok(&mut mcp_rev, "work_claim", claim_args).await;
    let rev_tok = claim["data"]["claim_token"].as_str().unwrap().to_owned();
    let secrets = [rev_tok.as_str(), rev_creds.access_token.as_str()];
    verify_active_review_template(env, &mut mcp_rev, &cat_rev, &secrets).await;
    verify_lost_reviewer_role_blocks_review_takeover(env, &rev_tok).await;
}

async fn run_project_pairs(env: &Cl722Env, pairs: &[(&'static str, &str)]) {
    for &(sql, arg) in pairs {
        sqlx::query(sql)
            .bind(PROJECT)
            .bind(arg)
            .execute(&env.fixture.pool)
            .await
            .unwrap();
    }
}

async fn seed_review_manifest(env: &Cl722Env) {
    let decision_text = "CL-722 review target fixture";
    let evidence = json!({
        "kind": "decision",
        "artifact_refs": [],
        "acceptance_evidence": [],
        "decision": {
            "text": decision_text,
            "sha256": Digest::hash(decision_text.as_bytes()),
        },
    });
    let digest = Digest::canonical(&evidence).expect("canonical manifest digest");
    let details = json!({"evidence": evidence});
    sqlx::query(
        "INSERT INTO checklist.manifests \
         (project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,details,created_at) \
         VALUES($1,$2,1,'cl722-review-task','cl722-rev-prior-att',$3,1,$4,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(REV_MANIFEST)
    .bind(digest.as_bytes())
    .bind(&details)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}

async fn seed_review_target(env: &Cl722Env) {
    run_project_pairs(
        env,
        &[
            (
                "INSERT INTO checklist.tickets \
                 (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness) \
                 VALUES($1,'cl722-review-task','CL722-10',2,$2,'review','Review Target','Verify target_manifest_id','work','high','ready')",
                EPIC_A,
            ),
            (
                "INSERT INTO checklist.attempts \
                 (project_id,id,revision,task_id,session_id,principal,phase,state,started_at) \
                 VALUES($1,'cl722-rev-prior-att',1,'cl722-review-task',$2,$2,'implementation','submitted',clock_timestamp())",
                env.worker_b.issuer_id.as_str(),
            ),
        ],
    )
    .await;
    seed_review_manifest(env).await;
    run_project_pairs(
        env,
        &[
            (
                "INSERT INTO checklist.review_requests \
                 (project_id,id,revision,task_id,manifest_id,gate,state,created_at) \
                 VALUES($1,$2,1,'cl722-review-task','cl722-manifest','review','queued',clock_timestamp())",
                REV_REQ,
            ),
            (
                "UPDATE checklist.tickets SET current_manifest_id=$2 WHERE project_id=$1 AND id='cl722-review-task'",
                REV_MANIFEST,
            ),
        ],
    )
    .await;
}

async fn verify_worker_only_cannot_claim_review(
    env: &Cl722Env,
    mcp_worker_only: &mut Mcp,
    cat_worker: &ToolCatalog,
) {
    let view = env
        .ok(
            mcp_worker_only,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    let rev = view["eligible_reviews"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["task_id"] == REV_TASK)
        .expect("REV_TASK in eligible_reviews");
    assert_eq!(
        (
            &rev["next_read"]["tool"],
            &rev["next_action"]["tool"],
            rev["action_template"].is_null(),
        ),
        (&json!("review_context"), &json!("review_context"), true),
        "{rev}"
    );
    validate_and_execute_my_work(env, mcp_worker_only, cat_worker, &view, &[]).await;
}

async fn verify_reviewer_only_sees_review_not_impl(
    env: &Cl722Env,
    mcp_rev: &mut Mcp,
    cat_rev: &ToolCatalog,
    token: &str,
) -> Value {
    let view = env
        .ok(
            mcp_rev,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    let sugg = view["eligible_suggestions"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["task_id"] == TASK_A2)
        .expect("TASK_A2 in suggestions");
    let rev = view["eligible_reviews"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["task_id"] == REV_TASK)
        .expect("REV_TASK in eligible_reviews");
    assert_eq!(
        (
            &sugg["next_read"]["tool"],
            &sugg["next_action"]["tool"],
            sugg["action_template"].is_null(),
            &rev["next_action"]["tool"],
            &rev["action_template"]["callable"],
            &rev["action_template"]["arguments"]["phase"],
        ),
        (
            &json!("task_context"),
            &json!("task_context"),
            true,
            &json!("work_claim"),
            &json!(true),
            &json!("review"),
        ),
        "{view}"
    );
    validate_and_execute_my_work(env, mcp_rev, cat_rev, &view, &[token]).await;
    rev["action_template"]["arguments"].clone()
}

async fn fetch_active_review(env: &Cl722Env, mcp: &mut Mcp) -> Value {
    env.ok(mcp, "my_work", json!({"project_id": PROJECT})).await
}

async fn verify_active_review_template(
    env: &Cl722Env,
    mcp_rev: &mut Mcp,
    cat_rev: &ToolCatalog,
    secrets: &[&str],
) {
    let view = fetch_active_review(env, mcp_rev).await;
    let active = &view["active_reviews"][0];
    assert_eq!(
        (
            &active["claim_state"],
            &active["next_read"]["tool"],
            &active["action_template"]["tool"],
            &active["action_template"]["arguments"]["target_manifest_id"],
            active["action_template"]["arguments"]
                .get("manifest_id")
                .is_none(),
            missing_field_names(active),
            missing_source(active, "direction_cursor"),
        ),
        (
            &json!("active_review"),
            &json!("review_context"),
            &json!("review_record"),
            &json!(REV_MANIFEST),
            true,
            vec!["claim_token", "verdict", "direction_cursor"],
            Some("review_context.direction_cursor_or_task_context.direction_cursor"),
        ),
        "{active}"
    );
    validate_and_execute_my_work(env, mcp_rev, cat_rev, &view, secrets).await;
}

async fn verify_lost_reviewer_role_blocks_review_takeover(env: &Cl722Env, rev_tok: &str) {
    let worker_now = env.enroll_role_worker(REV_CONV, &["worker"]).await;
    let mut mcp = env.mcp(&worker_now);
    let cat = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp).await);
    let view = fetch_active_review(env, &mut mcp).await;
    let active = &view["active_reviews"][0];
    assert_eq!(
        (
            &active["claim_state"],
            &active["next_read"]["tool"],
            &active["next_action"]["tool"],
            active["action_template"].is_null(),
        ),
        (
            &json!("changed_generation"),
            &json!("work_resume"),
            &json!("work_resume"),
            true,
        ),
        "{active}"
    );
    validate_and_execute_my_work(
        env,
        &mut mcp,
        &cat,
        &view,
        &[rev_tok, worker_now.access_token.as_str()],
    )
    .await;
}
