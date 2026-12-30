//! End-to-end PostgreSQL 19 MCP tests for CL-721: urgent-first `my_work` selection,
//! recipient/generation/role/reply-obligation filtering and deduplication, lower-bound counts,
//! continuations, honest idle reporting, bounded scan cost, and zero implicit acknowledgment.

use super::harness::{Pass31Env, SEED_TASK_A, SEED_TASK_B};
use super::my_work_flood_seed::{
    assert_unacknowledged, insert_distinct_roles_and_reply, insert_dup_role_direction,
    insert_flood, insert_old_acked_reply, seed_ineligible_deliveries, seed_urgent_work_mix,
};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[checklist_test_pg::pg_test]
async fn cl_721_owner_direction_and_urgent_work_survive_routine_flood() {
    let env = Pass31Env::new().await;
    let (mut mcp_a, mut mcp_b) = (env.mcp(&env.worker_a), env.mcp(&env.worker_b));
    seed_urgent_work_mix(&env, &mut mcp_a, &mut mcp_b).await;
    let (dir_msg, dir_del) = env
        .insert_owner_direction(
            PROJECT,
            SEED_TASK_A,
            &env.worker_a.issuer_id,
            1,
            "Older urgent direction",
        )
        .await;
    let routine_dels = insert_flood(
        &env,
        PROJECT,
        SEED_TASK_A,
        &env.worker_a.issuer_id,
        (1, 45, "queued", 10),
    )
    .await;

    let view = env
        .ok(&mut mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_flood_priorities(&view, &dir_msg);
    assert_flood_counts(&view);

    let narrow = env
        .ok(
            &mut mcp_a,
            "my_work",
            json!({"project_id": PROJECT, "limit": 5}),
        )
        .await;
    assert_eq!(
        narrow["recommended_next_step"]["kind"], "owner_direction",
        "{narrow}"
    );
    assert_eq!(narrow["attention"][0]["message_id"], dir_msg, "{narrow}");
    assert_eq!(narrow["messages"]["ordinary"].as_array().unwrap().len(), 5);
    assert_eq!(narrow["counts"]["unread_messages_ordinary"], 45);

    verify_ordinary_continuation(&env, &mut mcp_a, &view, 45).await;
    assert_unacknowledged(&env, PROJECT, &dir_del).await;
    assert_unacknowledged(&env, PROJECT, &routine_dels[0]).await;
}

fn assert_flood_priorities(view: &Value, dir_msg: &str) {
    assert_eq!(
        view["recommended_next_step"]["kind"], "owner_direction",
        "{view}"
    );
    let attn = view["attention"].as_array().unwrap();
    assert_eq!(attn[0]["kind"], "owner_direction", "{attn:?}");
    assert_eq!(attn[0]["message_id"], dir_msg, "{attn:?}");
    for kind in ["answered_request", "returned_review", "blocked_coworker"] {
        assert!(
            attn.iter().any(|i| i["kind"] == kind),
            "missing {kind}: {attn:?}"
        );
    }
}

fn assert_flood_counts(view: &Value) {
    for (k, v) in [
        ("owner_directions", 1),
        ("answered_requests", 1),
        ("returned_reviews", 1),
        ("blocked_coworkers", 1),
        ("outstanding_replies", 1),
        ("unread_messages_attention", 1),
        ("unread_messages_ordinary", 45),
    ] {
        assert_eq!(view["counts"][k], v, "count {k}: {view}");
    }
    assert_eq!(
        view["messages"]["needs_attention"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(view["messages"]["ordinary"].as_array().unwrap().len(), 20);
    assert_eq!(view["messages"]["ordinary_has_more"], true);
    assert_eq!(view["messages"]["ordinary_is_lower_bound"], false);
    assert_eq!(view["completeness"]["lower_bound_counts"], json!([]));
    assert_eq!(view["completeness"]["urgent_candidates_unchecked"], false);
}

async fn verify_ordinary_continuation(env: &Pass31Env, mcp: &mut Mcp, first: &Value, total: usize) {
    let mut seen = BTreeSet::new();
    let mut page = first.clone();
    loop {
        for item in page["messages"]["ordinary"].as_array().unwrap() {
            assert!(seen.insert(item["delivery_id"].as_str().unwrap().to_owned()));
        }
        let Some(cont) = page["sections"]["ordinary_messages"]["continuation"].as_object() else {
            break;
        };
        assert_eq!(cont["tool"], "my_work");
        page = env.ok(mcp, "my_work", cont["arguments"].clone()).await;
    }
    assert_eq!(seen.len(), total);
}

#[checklist_test_pg::pg_test]
async fn cl_721_recipient_generation_role_reply_obligation_and_dedup() {
    let env = Pass31Env::new().await;
    let (mut mcp_a, mut mcp_b) = (env.mcp(&env.worker_a), env.mcp(&env.worker_b));
    env.ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "phase": "implementation", "policy_revision": 1})).await;
    seed_ineligible_deliveries(&env).await;
    let ask = env.ok(&mut mcp_b, "message_send", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "body": "Ack does not satisfy", "expects_reply": true})).await;
    let ask_id = ask["data"]["id"].as_str().unwrap().to_owned();
    let ask_del = ask["data"]["deliveries"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    env.ok(
        &mut mcp_a,
        "message_ack",
        json!({"project_id": PROJECT, "delivery_id": ask_del}),
    )
    .await;

    let (dup_msg, dup_q_del) = insert_dup_role_direction(&env, &env.worker_a.issuer_id).await;
    let dual_msg = insert_distinct_roles_and_reply(&env, &env.worker_a.issuer_id).await;
    let view = env
        .ok(
            &mut mcp_a,
            "my_work",
            json!({"project_id": PROJECT, "limit": 5}),
        )
        .await;
    assert_filtering_and_dedup(&view, (&ask_id, &dup_msg, &dup_q_del, &dual_msg));

    env.ok(&mut mcp_a, "message_send", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "reply_to": ask_id, "body": "Answered"})).await;
    let after = env
        .ok(&mut mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert!(
        !after["attention"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "expected_reply" && i["message_id"] == ask_id)
    );
}

fn assert_filtering_and_dedup(
    view: &Value,
    (ask_id, dup_msg, dup_q_del, dual_msg): (&str, &str, &str, &str),
) {
    let raw = view.to_string();
    for forbidden in ["For worker B", "Stale gen", "Stale grant", "Null grant"] {
        assert!(!raw.contains(forbidden), "leaked {forbidden}: {view}");
    }
    let attn = view["attention"].as_array().unwrap();
    let dups: Vec<&Value> = attn
        .iter()
        .filter(|i| i["kind"] == "owner_direction" && i["message_id"] == dup_msg)
        .collect();
    assert_eq!(dups.len(), 1, "{attn:?}");
    assert_eq!(dups[0]["delivery_count"], 2);
    assert_eq!(dups[0]["delivery_id"], dup_q_del);
    let duals: Vec<&Value> = attn
        .iter()
        .filter(|i| i["kind"] == "owner_direction" && i["message_id"] == dual_msg)
        .collect();
    assert_eq!(duals.len(), 2, "{attn:?}");
    assert!(attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == dual_msg
        && i["responsible_role"] == "handler"));
    assert!(!attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == dual_msg
        && i["responsible_role"] == "triage_orchestrator"));
    assert!(attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == ask_id
        && i["acknowledged"] == true));
    assert!(
        view["messages"]["needs_attention"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["message_id"] == ask_id && m["acknowledged"] == true)
    );
}

#[checklist_test_pg::pg_test]
async fn cl_721_lower_bounds_continuations_never_false_idle_and_bounded_cost() {
    let env = Pass31Env::new().await;
    let mut mcp_b = env.mcp(&env.worker_b);
    let (old_dir, old_del) = env
        .insert_owner_direction(
            OTHER_PROJECT,
            SEED_TASK_B,
            &env.worker_b.issuer_id,
            1,
            "Buried past 200",
        )
        .await;
    let _ = insert_flood(
        &env,
        OTHER_PROJECT,
        SEED_TASK_B,
        &env.worker_b.issuer_id,
        (1, 210, "queued", 60),
    )
    .await;

    let p1 = env
        .ok(
            &mut mcp_b,
            "my_work",
            json!({"project_id": OTHER_PROJECT, "include_suggestions": false}),
        )
        .await;
    assert_truncated_page(&p1, "queued_deliveries_scanned", "queued_scan_truncated");
    let p2 = env
        .ok(
            &mut mcp_b,
            "my_work",
            p1["recommended_next_step"]["next_action"]["arguments"].clone(),
        )
        .await;
    assert_eq!(
        p2["recommended_next_step"]["kind"], "owner_direction",
        "{p2}"
    );
    assert_eq!(p2["attention"][0]["message_id"], old_dir, "{p2}");
    assert_eq!(p2["completeness"]["urgent_candidates_unchecked"], false);
    assert_unacknowledged(&env, OTHER_PROJECT, &old_del).await;

    verify_acked_scan_bound(&env).await;
}

fn assert_truncated_page(page: &Value, scanned_key: &str, trunc_key: &str) {
    assert_eq!(page["completeness"]["delivery_scan_limit"], 200, "{page}");
    assert_eq!(page["completeness"][scanned_key], 200, "{page}");
    assert_eq!(page["completeness"][trunc_key], true, "{page}");
    assert_eq!(page["completeness"]["urgent_candidates_unchecked"], true);
    assert_eq!(page["completeness"]["queue_complete"], false);
    assert_eq!(page["recommended_next_step"]["kind"], "incomplete_scan");
    assert_eq!(page["recommended_next_step"]["complete"], false);
    let lbs = page["completeness"]["lower_bound_counts"]
        .as_array()
        .unwrap();
    assert!(lbs.contains(&json!("urgent_attention")), "{lbs:?}");
    assert!(lbs.contains(&json!("owner_directions")), "{lbs:?}");
}

async fn verify_acked_scan_bound(env: &Pass31Env) {
    let mut mcp_s = env.mcp(&env.single_project_worker);
    let old_msg = insert_old_acked_reply(env, &env.single_project_worker.issuer_id).await;
    let _ = insert_flood(
        env,
        PROJECT,
        SEED_TASK_A,
        &env.single_project_worker.issuer_id,
        (1, 210, "acknowledged", 60),
    )
    .await;
    let p1 = env
        .ok(
            &mut mcp_s,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": false}),
        )
        .await;
    assert_truncated_page(
        &p1,
        "acknowledged_deliveries_scanned",
        "acknowledged_scan_truncated",
    );
    let p2 = env
        .ok(
            &mut mcp_s,
            "my_work",
            p1["recommended_next_step"]["next_action"]["arguments"].clone(),
        )
        .await;
    assert_eq!(
        p2["recommended_next_step"]["kind"], "expected_reply",
        "{p2}"
    );
    assert_eq!(p2["attention"][0]["message_id"], old_msg, "{p2}");
    assert_eq!(p2["completeness"]["acknowledged_scan_truncated"], false);
}
