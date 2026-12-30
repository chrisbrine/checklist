//! CL-646 (actionable deduplicated session_inbox) and CL-650 (exact notification pointer read).

use super::harness::{Pass32Env, TASK_A1, TASK_B1, TRIAGE_A};
use crate::suite_pass32::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn actionable_inbox_deduplicates_skips_old_history_and_handles_expired_cursor() {
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    let (attempt_a, _) = env.claim_ticket(&mut mcp_a, PROJECT, TASK_A1).await;
    seed_acknowledged_history(&env, 60).await;

    let sent = env
        .ok(
            &mut mcp_b,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "body": "Unique actionable blocker payload for CL-646.",
                "purpose": "blocker",
                "action_requested": "Verify migration column",
                "expects_reply": true,
            }),
        )
        .await;
    let msg_id = sent["data"]["id"].as_str().unwrap();
    insert_duplicate_role_delivery(&env, msg_id).await;

    let legacy_bytes = env
        .ok(&mut mcp_a, "session_inbox", json!({"project_id": PROJECT}))
        .await
        .to_string()
        .len();
    assert_actionable_dedup_and_bytes(&env, &mut mcp_a, &attempt_a, msg_id, legacy_bytes).await;
    assert_history_and_cursor_reset(&env, &mut mcp_a).await;
}

async fn assert_actionable_dedup_and_bytes(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    attempt_a: &str,
    msg_id: &str,
    legacy_bytes: usize,
) {
    let actionable = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({
                "project_id": PROJECT,
                "task_id": "SHARED-1",
                "attempt_id": attempt_a,
                "view": "actionable",
                "action_types": ["unread", "expects_reply", "blocker"],
            }),
        )
        .await;
    assert_eq!(actionable["view"], "actionable");
    assert_eq!(actionable["items"].as_array().unwrap().len(), 1);
    let item = &actionable["items"][0];
    assert_eq!(item["message_id"], msg_id);
    assert_eq!(item["delivery_count"], 2);
    assert_eq!(item["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(actionable["pending_counts"]["unread_messages"], 1);
    assert_eq!(actionable["pending_counts"]["unread_deliveries"], 2);
    assert_eq!(actionable["pending_counts"]["expects_reply"], 1);
    assert_eq!(actionable["pending_counts"]["bounded"], false);
    assert_eq!(
        item["message"]["body"],
        "Unique actionable blocker payload for CL-646."
    );
    assert!(
        !item["deliveries"]
            .to_string()
            .contains("Unique actionable blocker payload for CL-646."),
        "deliveries must hold references only, not duplicated message bodies: {item}"
    );
    let wire = actionable.to_string();
    assert!(
        wire.len() * 3 < legacy_bytes,
        "actionable={}B should be far smaller than legacy={}B",
        wire.len(),
        legacy_bytes
    );
}

async fn assert_history_and_cursor_reset(env: &Pass32Env, mcp_a: &mut Mcp) {
    let history = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({"project_id": PROJECT, "view": "history", "limit": 10}),
        )
        .await;
    assert_eq!(history["items"].as_array().unwrap().len(), 10);
    assert_eq!(history["has_more"], true);
    assert_eq!(history["pending_counts"]["actionable_messages"], 0);

    let still_unread = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({"project_id": PROJECT, "view": "actionable"}),
        )
        .await;
    assert_eq!(still_unread["pending_counts"]["unread_messages"], 1);

    let reset = env
        .err(
            mcp_a,
            "session_inbox",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "triage_id": TRIAGE_A,
                "view": "actionable",
                "action_types": ["unread"],
                "since_cursor": "not-a-valid-cursor",
            }),
        )
        .await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
    let next = &reset["recovery"]["next_action"]["arguments"];
    assert_eq!(next["view"], "actionable");
    assert_eq!(next["action_types"], json!(["unread"]));
    assert!(next.get("since_cursor").is_none());
}

#[checklist_test_pg::pg_test]
async fn notification_pointer_opens_exact_message_across_same_key_projects_and_revalidates_scope() {
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    env.claim_ticket(&mut mcp_a, PROJECT, TASK_A1).await;
    env.claim_ticket(&mut mcp_a, OTHER_PROJECT, TASK_B1).await;

    let alpha_del = send_delivery(
        &env,
        &mut mcp_b,
        PROJECT,
        TASK_A1,
        "Alpha project exact notification body.",
        true,
    )
    .await;
    let beta_del = send_delivery(
        &env,
        &mut mcp_b,
        OTHER_PROJECT,
        TASK_B1,
        "Beta project exact notification body.",
        false,
    )
    .await;
    let alpha_ref = read_pending_ref(&env, &mut mcp_a, &alpha_del).await;
    assert_exact_opens(&env, &mut mcp_a, &alpha_ref, &beta_del).await;
    assert_ack_and_scope_refusals(&env, &mut mcp_a, &mut mcp_b, &alpha_del, &alpha_ref).await;
}

async fn send_delivery(
    env: &Pass32Env,
    mcp: &mut Mcp,
    project: &str,
    task: &str,
    body: &str,
    expects_reply: bool,
) -> String {
    let sent = env
        .ok(
            mcp,
            "message_send",
            json!({
                "project_id": project,
                "task_id": task,
                "body": body,
                "expects_reply": expects_reply,
            }),
        )
        .await;
    sent["data"]["deliveries"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn read_pending_ref(env: &Pass32Env, mcp_a: &mut Mcp, alpha_del: &str) -> String {
    let info = env.ok(mcp_a, "project_list", json!({})).await;
    let pending_items = info["_checklist"]["pending_notes"]["items"]
        .as_array()
        .expect("pending_notes items present");
    assert!(pending_items.len() >= 2, "{info}");
    let alpha_hint = pending_items
        .iter()
        .find(|item| item["delivery_id"] == alpha_del)
        .expect("alpha delivery in pending_notes");
    assert_eq!(alpha_hint["read_route"]["arguments"]["project_id"], PROJECT);
    assert_eq!(
        alpha_hint["read_route"]["arguments"]["delivery_id"],
        alpha_del
    );
    // CL-735: the sealed pointer appears once per item; the route does not repeat it.
    assert!(
        alpha_hint["read_route"]["arguments"]
            .get("notification_ref")
            .is_none()
    );
    let token = alpha_hint["notification_ref"]
        .as_str()
        .expect("sealed notification_ref");
    assert_eq!(alpha_hint.to_string().matches(token).count(), 1);
    token.to_owned()
}

async fn assert_exact_opens(env: &Pass32Env, mcp_a: &mut Mcp, alpha_ref: &str, beta_del: &str) {
    let opened = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({"notification_ref": alpha_ref}),
        )
        .await;
    assert_eq!(opened["view"], "exact");
    assert_eq!(opened["item"]["project_id"], PROJECT);
    assert_eq!(
        opened["item"]["message"]["body"],
        "Alpha project exact notification body."
    );
    assert!(
        !opened
            .to_string()
            .contains("Beta project exact notification body.")
    );

    let opened_beta = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({"project_id": OTHER_PROJECT, "delivery_id": beta_del}),
        )
        .await;
    assert_eq!(opened_beta["view"], "exact");
    assert_eq!(opened_beta["item"]["project_id"], OTHER_PROJECT);
    assert_eq!(
        opened_beta["item"]["message"]["body"],
        "Beta project exact notification body."
    );
}

async fn assert_ack_and_scope_refusals(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    alpha_del: &str,
    alpha_ref: &str,
) {
    let acked = env
        .ok(
            mcp_a,
            "message_ack",
            json!({"project_id": PROJECT, "delivery_id": alpha_del}),
        )
        .await;
    assert_eq!(acked["data"]["state"], "acknowledged");
    let after_ack: Value = env
        .ok(
            mcp_a,
            "session_inbox",
            json!({"notification_ref": alpha_ref}),
        )
        .await;
    assert!(
        after_ack["item"]["action_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("expects_reply")),
        "expects_reply must remain active after message_ack: {after_ack}"
    );
    let foreign = env
        .err(
            mcp_b,
            "session_inbox",
            json!({"notification_ref": alpha_ref}),
        )
        .await;
    assert_eq!(foreign["error"]["code"], "CURSOR_RESET", "{foreign}");

    let rebound = env.reenroll_worker_a().await;
    let mut mcp_a_gen2 = env.mcp(&rebound);
    let stale = env
        .err(
            &mut mcp_a_gen2,
            "session_inbox",
            json!({"notification_ref": alpha_ref}),
        )
        .await;
    assert_eq!(stale["error"]["code"], "FORBIDDEN", "{stale}");
}

async fn seed_acknowledged_history(env: &Pass32Env, count: usize) {
    for idx in 0..count {
        let msg_id = Uuid::new_v4().to_string();
        let del_id = Uuid::new_v4().to_string();
        let body = format!("Old acknowledged filler note #{idx} {}", "z".repeat(120));
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_session_id,author_kind,origin,kind,
              effective_audience,body,requires_action,created_at)
             VALUES($1,$2,1,$3,$4,$5,'worker','agent','note','all',$6,false,clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&msg_id)
        .bind(TASK_A1)
        .bind(&env.worker_b.issuer_id)
        .bind(&env.worker_b.issuer_id)
        .bind(&body)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_role,state,external_outcome,created_at,acknowledged_at,details)
             VALUES($1,$2,1,$3,$4,$5,'handler','acknowledged','never_dispatched',
                    clock_timestamp(),clock_timestamp(),'{\"live_copy\":true}'::jsonb)",
        )
        .bind(PROJECT)
        .bind(&del_id)
        .bind(&msg_id)
        .bind(&env.worker_a.issuer_id)
        .bind(env.worker_a.issuer_generation.parse::<i64>().unwrap())
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    }
}

async fn insert_duplicate_role_delivery(env: &Pass32Env, message_id: &str) {
    let dup_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.deliveries
         (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
          recipient_attempt_id,recipient_role,state,external_outcome,created_at,details)
         SELECT project_id,$2,1,message_id,recipient_session_id,recipient_generation,
                recipient_attempt_id,'triage_orchestrator','queued','never_dispatched',
                clock_timestamp(),details - 'live_copy'
         FROM checklist.deliveries WHERE project_id=$1 AND message_id=$3 LIMIT 1",
    )
    .bind(PROJECT)
    .bind(&dup_id)
    .bind(message_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}
