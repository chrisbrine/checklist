//! Regression tests for CL-646 merged-stream horizon and malformed-batch pagination.

use super::harness::{Pass32Env, TASK_A1};
use crate::suite_pass32::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn actionable_merged_streams_trim_to_capped_horizon_without_skipping() {
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    env.claim_ticket(&mut mcp_a, PROJECT, TASK_A1).await;

    let other_expected = json!({
        "expected_response": {
            "state": "partially_answered",
            "mode": "tracked",
            "recipients": [{"session_id": env.worker_b.issuer_id, "state": "pending", "role": "handler"}],
            "required_count": 1,
            "answers": []
        }
    });
    seed_batch(&env, 204, "acknowledged", &other_expected, json!({"live_copy": true})).await;

    let owed_expected = json!({
        "expected_response": {
            "state": "pending",
            "mode": "tracked",
            "recipients": [{"session_id": env.worker_a.issuer_id, "state": "pending", "role": "handler"}],
            "required_count": 1,
            "answers": []
        }
    });
    let owed_msg = seed_batch(&env, 1, "acknowledged", &owed_expected, json!({"live_copy": true}))
        .await
        .pop()
        .unwrap();

    let later_queued = env
        .ok(
            &mut mcp_b,
            "message_send",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "Queued after capped acked stream."}),
        )
        .await;
    let queued_msg = later_queued["data"]["id"].as_str().unwrap().to_owned();

    let page1 = actionable_page(&env, &mut mcp_a, None).await;
    assert_eq!(page1["items"].as_array().unwrap().len(), 0, "horizon must trim later queued row: {page1}");
    assert_eq!(page1["has_more"], true, "{page1}");

    let page2 = actionable_page(&env, &mut mcp_a, page1["next_cursor"].as_str()).await;
    let ids: Vec<&str> = page2["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|it| it["message_id"].as_str())
        .collect();
    assert_eq!(ids, vec![owed_msg.as_str(), queued_msg.as_str()], "page2 must preserve both streams: {page2}");
    assert_eq!(page2["has_more"], false, "{page2}");
}

#[checklist_test_pg::pg_test]
async fn actionable_advances_cursor_past_capped_malformed_batch() {
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    env.claim_ticket(&mut mcp_a, PROJECT, TASK_A1).await;

    seed_batch(
        &env,
        205,
        "queued",
        &json!({}),
        json!({"live_copy": true, "canonical_record_invalid": true}),
    )
    .await;
    let valid = env
        .ok(
            &mut mcp_b,
            "message_send",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "Valid queued note after malformed batch."}),
        )
        .await;
    let valid_id = valid["data"]["id"].as_str().unwrap();

    let page1 = actionable_page(&env, &mut mcp_a, None).await;
    assert_eq!(page1["items"].as_array().unwrap().len(), 0, "{page1}");
    assert_eq!(page1["skipped_malformed"], 201, "{page1}");
    assert_eq!(page1["has_more"], true, "{page1}");

    let page2 = actionable_page(&env, &mut mcp_a, page1["next_cursor"].as_str()).await;
    assert_eq!(page2["skipped_malformed"], 4, "{page2}");
    assert_eq!(page2["has_more"], false, "{page2}");
    let items = page2["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{page2}");
    assert_eq!(items[0]["message_id"], valid_id);
}

async fn actionable_page(env: &Pass32Env, mcp: &mut Mcp, cursor: Option<&str>) -> Value {
    let mut args = json!({"project_id": PROJECT, "view": "actionable"});
    if let Some(tok) = cursor {
        args["cursor"] = json!(tok);
    }
    env.ok(mcp, "session_inbox", args).await
}

async fn seed_batch(
    env: &Pass32Env,
    count: i64,
    delivery_state: &str,
    msg_details: &Value,
    del_details: Value,
) -> Vec<String> {
    let generation = env.worker_a.issuer_generation.parse::<i64>().unwrap();
    sqlx::query_scalar(
        "WITH ids AS (
             SELECT g, gen_random_uuid()::text AS mid, gen_random_uuid()::text AS did
             FROM generate_series(1, $1) AS g
         ),
         ins_msg AS (
             INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_session_id,author_kind,origin,kind,
              effective_audience,body,requires_action,created_at,details)
             SELECT $2, mid, 1, $3, $4, $4, 'worker', 'agent', 'note', 'all',
                    'Batch row ' || g::text, false, clock_timestamp(), $5
             FROM ids ORDER BY g
         )
         INSERT INTO checklist.deliveries
         (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
          recipient_role,state,external_outcome,created_at,acknowledged_at,details)
         SELECT $2, did, 1, mid, $6, $7, 'handler', $8, 'never_dispatched', clock_timestamp(),
                CASE WHEN $8='acknowledged' THEN clock_timestamp() ELSE NULL END, $9
         FROM ids ORDER BY g
         RETURNING message_id::text",
    )
    .bind(count)
    .bind(PROJECT)
    .bind(TASK_A1)
    .bind(&env.worker_b.issuer_id)
    .bind(msg_details)
    .bind(&env.worker_a.issuer_id)
    .bind(generation)
    .bind(delivery_state)
    .bind(&del_details)
    .fetch_all(&env.fixture.pool)
    .await
    .unwrap()
}
