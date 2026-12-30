//! End-to-end PostgreSQL 19 + live MCP scenarios for changed authorization generation,
//! narrowed read-only grants, and stale revisions (CL-722).

#[path = "roles_reviews.rs"]
mod roles_reviews;

use super::env::{Cl722Env, TASK_A1, TASK_A2, TRIAGE_A};
use super::schema::{ToolCatalog, validate_and_execute_my_work};
use crate::suite_pass39_cl722::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) async fn run() {
    let env = Cl722Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    let mut mcp_narrow = env.mcp(&env.narrow_worker);
    let cat_narrow = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_narrow).await);

    env.ok(&mut mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1})).await;
    env.ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": TASK_A1, "expected_revision": 1, "phase": "implementation", "policy_revision": 1})).await;
    let gen2 = env.reenroll_worker_a().await;
    let mut mcp_a2 = env.mcp(&gen2);
    let cat_a2 = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_a2).await);
    verify_reenrolled_orchestration(&env, &mut mcp_a2, &cat_a2, &gen2.access_token).await;

    let gen3 = env.reenroll_worker_a_changed_grant().await;
    let mut mcp_a3 = env.mcp(&gen3);
    let cat_a3 = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_a3).await);
    let gen3_view = verify_changed_generation(&env, &mut mcp_a3, &cat_a3, &gen3.access_token).await;

    verify_narrowed_grant(&env, &mut mcp_narrow, &cat_narrow).await;
    verify_stale_revision(&env, &mut mcp_a3, &mut mcp_b, &cat_a3, &gen3_view).await;
    roles_reviews::verify(&env, &mut mcp_a3, &cat_a3).await;
}

async fn verify_reenrolled_orchestration(
    env: &Cl722Env,
    mcp_a2: &mut Mcp,
    cat_a2: &ToolCatalog,
    token: &str,
) {
    let view = env
        .ok(
            mcp_a2,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    assert_eq!(
        (
            &view["active_claims"][0]["claim_state"],
            &view["coordination"][0]["recovery_required"],
            &view["coordination"][0]["next_read"]["tool"],
            &view["coordination"][0]["action_template"]["tool"],
        ),
        (
            &json!("active_claim"),
            &json!(true),
            &json!("work_resume"),
            &json!("triage_orchestrate"),
        ),
        "{view}"
    );
    validate_and_execute_my_work(env, mcp_a2, cat_a2, &view, &[token]).await;
}

async fn verify_changed_generation(
    env: &Cl722Env,
    mcp_a3: &mut Mcp,
    cat_a3: &ToolCatalog,
    token: &str,
) -> Value {
    let view = env
        .ok(
            mcp_a3,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    assert_eq!(
        (
            &view["active_claims"][0]["claim_state"],
            &view["active_claims"][0]["next_read"]["tool"],
            &view["active_claims"][0]["action_template"]["tool"],
            view["coordination"].as_array().unwrap().is_empty(),
        ),
        (
            &json!("changed_generation"),
            &json!("work_resume"),
            &json!("work_takeover"),
            true,
        ),
        "{view}"
    );
    validate_and_execute_my_work(env, mcp_a3, cat_a3, &view, &[token]).await;
    view
}

async fn verify_narrowed_grant(env: &Cl722Env, mcp_narrow: &mut Mcp, cat_narrow: &ToolCatalog) {
    let (_, narrow_del) = env
        .insert_owner_direction(TASK_A2, &env.narrow_worker.issuer_id, "Read-only check")
        .await;
    let view = env
        .ok(
            mcp_narrow,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    assert_eq!(
        view["recommended_next_step"]["next_read"]["tool"],
        "session_inbox"
    );
    assert!(view["recommended_next_step"]["action_template"].is_null());
    assert_eq!(
        view["eligible_suggestions"]["items"][0]["next_read"]["tool"],
        "service_info"
    );
    assert!(view["eligible_suggestions"]["items"][0]["action_template"].is_null());
    validate_and_execute_my_work(
        env,
        mcp_narrow,
        cat_narrow,
        &view,
        &[env.narrow_worker.access_token.as_str()],
    )
    .await;
    assert!(!env.delivery_acked(&narrow_del).await);
}

async fn verify_stale_revision(
    env: &Cl722Env,
    mcp_a2: &mut Mcp,
    mcp_b: &mut Mcp,
    cat_a2: &ToolCatalog,
    snapshot: &Value,
) {
    let sugg = snapshot["eligible_suggestions"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["task_id"] == TASK_A2)
        .expect("TASK_A2 in suggestions");
    let stale_rev = sugg["task_revision"].as_i64().unwrap();
    env.ok(mcp_b, "task_edit", json!({"project_id": PROJECT, "task_id": TASK_A2, "expected_revision": stale_rev, "patch": {"title": "Moved revision"}})).await;

    let fresh = env
        .ok(
            mcp_a2,
            sugg["next_read"]["tool"].as_str().unwrap(),
            sugg["next_read"]["arguments"].clone(),
        )
        .await;
    assert_eq!(fresh["task"]["revision"], stale_rev + 1);

    let conflict = env
        .err(
            mcp_a2,
            "work_claim",
            sugg["action_template"]["arguments"].clone(),
        )
        .await;
    assert_eq!(conflict["error"]["code"], "REVISION_CONFLICT", "{conflict}");
    assert_eq!(conflict["recovery"]["current_revision"], stale_rev + 1);
    let rec_next = &conflict["recovery"]["next_action"];
    assert_eq!(rec_next["tool"], "task_context");
    assert_eq!(rec_next["callable"], true);
    cat_a2.validate_call(rec_next);
    let refreshed = env
        .ok(mcp_a2, "task_context", rec_next["arguments"].clone())
        .await;
    assert_eq!(refreshed["task"]["revision"], stale_rev + 1);
}
