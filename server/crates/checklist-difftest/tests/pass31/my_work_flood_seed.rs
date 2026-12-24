//! PostgreSQL fixture seed helpers for CL-721 `my_work` flood/filtering/completeness tests.

use super::harness::{EPIC_A, Pass31Env, SEED_TASK_A, TRIAGE_A};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(super) struct DeliverySeed<'a> {
    pub(super) project: &'a str,
    pub(super) task_id: &'a str,
    pub(super) recipient: &'a str,
    pub(super) generation: i64,
    pub(super) role: &'a str,
    pub(super) state: &'a str,
    pub(super) offset_secs: i32,
}

async fn insert_msg_delivery(
    env: &Pass31Env,
    seed: &DeliverySeed<'_>,
    body: &str,
    details: &Value,
) -> (String, String) {
    let msg_id = uuid::Uuid::new_v4().to_string();
    let del_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,requires_action,created_at,details) \
         VALUES($1,$2,1,$3,'system','system','agent','note','all',$4,false,clock_timestamp()+make_interval(secs=>$5),$6::jsonb)",
    )
    .bind(seed.project)
    .bind(&msg_id)
    .bind(seed.task_id)
    .bind(body)
    .bind(seed.offset_secs)
    .bind(details)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,recipient_role,state,acknowledged_at,external_outcome,created_at) \
         VALUES($1,$2,1,$3,$4,$5,$6,$7,CASE WHEN $7='acknowledged' THEN clock_timestamp()+make_interval(secs=>$8) ELSE NULL END,'never_dispatched',clock_timestamp()+make_interval(secs=>$8))",
    )
    .bind(seed.project)
    .bind(&del_id)
    .bind(&msg_id)
    .bind(seed.recipient)
    .bind(seed.generation)
    .bind(seed.role)
    .bind(seed.state)
    .bind(seed.offset_secs)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    (msg_id, del_id)
}

async fn set_role_and_add_copy(
    env: &Pass31Env,
    msg_id: &str,
    primary_del: &str,
    recipient: &str,
    copy_role: &str,
    copy_state: &str,
) {
    sqlx::query(
        "UPDATE checklist.deliveries SET recipient_role='handler' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(primary_del)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,recipient_role,state,acknowledged_at,external_outcome,created_at) \
         VALUES($1,$2,1,$3,$4,1,$5,$6,CASE WHEN $6='acknowledged' THEN clock_timestamp() ELSE NULL END,'never_dispatched',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(msg_id)
    .bind(recipient)
    .bind(copy_role)
    .bind(copy_state)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}

pub(super) async fn seed_urgent_work_mix(env: &Pass31Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    env.ok(mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1})).await;
    let cw = env.ok(mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Blocked Coworker", "brief": "Concrete", "readiness": "ready", "epic_id": EPIC_A, "triage_id": TRIAGE_A})).await;
    let cw_id = cw["data"]["id"].as_str().unwrap().to_owned();
    let bc = env.ok(mcp_b, "work_claim", json!({"project_id": PROJECT, "task_id": cw_id, "expected_revision": 1, "phase": "implementation", "policy_revision": 1})).await;
    env.ok(mcp_b, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": bc["data"]["id"], "claim_token": bc["data"]["claim_token"], "progress": "Blocked", "waiting_for_resource": "pg-slot"})).await;
    env.ok(mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "phase": "implementation", "policy_revision": 1})).await;
    let req = env.ok(mcp_a, "human_request_create", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "title": "Need decision", "blocking": true, "questions": [{"id": "q1", "prompt": "Go?", "kind": "free_text", "required": true}]})).await;
    env.answer_human_request(
        PROJECT,
        req["data"]["id"].as_str().unwrap(),
        json!({"q1": "Yes"}),
    )
    .await;
    seed_returned_review(env, &env.worker_a.issuer_id).await;
    env.ok(mcp_a, "message_send", json!({"project_id": PROJECT, "task_id": cw_id, "body": "Confirm ETA", "expects_reply": true})).await;
}

async fn seed_returned_review(env: &Pass31Env, session_id: &str) {
    let db = &env.fixture.pool;
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness) VALUES($1,'cl721-ret','SHARED-721',1,$2,'queued','Returned Ticket','Fix finding','work','high','ready')")
        .bind(PROJECT).bind(EPIC_A).execute(db).await.unwrap();
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,started_at) VALUES($1,'cl721-ret-att',1,'cl721-ret',$2,$2,'implementation','submitted',clock_timestamp())")
        .bind(PROJECT).bind(session_id).execute(db).await.unwrap();
    sqlx::query("INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,created_at) VALUES($1,'cl721-ret-f',1,'cl721-ret','review','blocking','open',clock_timestamp())")
        .bind(PROJECT).execute(db).await.unwrap();
}

pub(super) async fn seed_ineligible_deliveries(env: &Pass31Env) {
    let _ = env
        .insert_owner_direction(
            PROJECT,
            SEED_TASK_A,
            &env.worker_b.issuer_id,
            1,
            "For worker B",
        )
        .await;
    let _ = env
        .insert_owner_direction(
            PROJECT,
            SEED_TASK_A,
            &env.worker_a.issuer_id,
            99,
            "Stale gen",
        )
        .await;
    let (_, stale_del) = env
        .insert_owner_direction(
            PROJECT,
            SEED_TASK_A,
            &env.worker_a.issuer_id,
            1,
            "Stale grant",
        )
        .await;
    sqlx::query("UPDATE checklist.deliveries SET details=jsonb_build_object('recipient_grant',jsonb_build_object('project_grant_generation',999)) WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&stale_del).execute(&env.fixture.pool).await.unwrap();
    let (_, null_del) = env
        .insert_owner_direction(
            PROJECT,
            SEED_TASK_A,
            &env.worker_a.issuer_id,
            1,
            "Null grant",
        )
        .await;
    sqlx::query("UPDATE checklist.deliveries SET details=jsonb_build_object('recipient_grant',jsonb_build_object('project_grant_generation',null)) WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&null_del).execute(&env.fixture.pool).await.unwrap();
    insert_non_owed_acked(env, &env.worker_a.issuer_id, 25).await;
}

pub(super) async fn insert_flood(
    env: &Pass31Env,
    project: &str,
    task_id: &str,
    recipient: &str,
    (generation, count, state, base_secs): (i64, usize, &str, i32),
) -> Vec<String> {
    let details = json!({"purpose": "status_update"});
    let mut dels = Vec::with_capacity(count);
    for i in 1..=count {
        let seed = DeliverySeed {
            project,
            task_id,
            recipient,
            generation,
            role: "handler",
            state,
            offset_secs: base_secs + i as i32,
        };
        let (_, del_id) = insert_msg_delivery(env, &seed, &format!("Routine #{i}"), &details).await;
        dels.push(del_id);
    }
    dels
}

async fn insert_non_owed_acked(env: &Pass31Env, recipient: &str, count: usize) {
    let details = json!({
        "expected_response": {
            "state": "partially_answered", "sender_session_id": env.worker_b.issuer_id, "responsible_role": "handler",
            "recipients": [
                {"session_id": env.worker_b.issuer_id, "role": "handler", "state": "pending"},
                {"session_id": recipient, "role": "triage_orchestrator", "state": "answered"}
            ]
        }
    });
    for i in 1..=count {
        let seed = DeliverySeed {
            project: PROJECT,
            task_id: SEED_TASK_A,
            recipient,
            generation: 1,
            role: "triage_orchestrator",
            state: "acknowledged",
            offset_secs: 100 + i as i32,
        };
        let _ = insert_msg_delivery(env, &seed, &format!("Non-owed #{i}"), &details).await;
    }
}

pub(super) async fn insert_dup_role_direction(
    env: &Pass31Env,
    recipient: &str,
) -> (String, String) {
    let (msg_id, q_del) = env
        .insert_owner_direction(PROJECT, SEED_TASK_A, recipient, 1, "Dup role")
        .await;
    set_role_and_add_copy(env, &msg_id, &q_del, recipient, "handler", "acknowledged").await;
    (msg_id, q_del)
}

pub(super) async fn insert_distinct_roles_and_reply(env: &Pass31Env, recipient: &str) -> String {
    let (msg_id, first_del) = env
        .insert_owner_direction(PROJECT, SEED_TASK_A, recipient, 1, "Dual role")
        .await;
    let exp = json!({"state": "pending", "sender_session_id": "human", "responsible_role": "handler", "recipients": [{"session_id": recipient, "role": "handler", "state": "pending"}]});
    sqlx::query("UPDATE checklist.messages SET details=jsonb_build_object('expected_response',$3::jsonb) WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&msg_id).bind(&exp).execute(&env.fixture.pool).await.unwrap();
    set_role_and_add_copy(
        env,
        &msg_id,
        &first_del,
        recipient,
        "triage_orchestrator",
        "queued",
    )
    .await;
    msg_id
}

pub(super) async fn insert_old_acked_reply(env: &Pass31Env, recipient: &str) -> String {
    let details = json!({
        "expected_response": {
            "state": "pending", "sender_session_id": env.worker_a.issuer_id, "responsible_role": "handler",
            "recipients": [{"session_id": recipient, "role": "handler", "state": "pending"}]
        }
    });
    let seed = DeliverySeed {
        project: PROJECT,
        task_id: SEED_TASK_A,
        recipient,
        generation: 1,
        role: "handler",
        state: "acknowledged",
        offset_secs: -3600,
    };
    insert_msg_delivery(env, &seed, "Buried acked reply", &details)
        .await
        .0
}

pub(super) async fn assert_unacknowledged(env: &Pass31Env, project: &str, delivery_id: &str) {
    let (state, acked): (String, Option<String>) = sqlx::query_as(
        "SELECT state, acknowledged_at::text FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(delivery_id)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    assert_eq!(state, "queued");
    assert!(
        acked.is_none(),
        "my_work must never implicitly acknowledge deliveries"
    );
}
