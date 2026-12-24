//! Cross-project repeated-ID attribution, visibility, cursor reset, and zero-ack proof (CL-716 item 3).

use super::harness::{BoundedEnv, revoke_default_projects};
use super::isolation_seed::{
    PROJ_A, PROJ_B, SHARED_CONV_MSG, SHARED_MSG, SHARED_TASK, SHARED_TRIAGE,
    seed_two_projects_with_repeated_ids,
};
use checklist_store_activity_service::activity::ChangesReadQuery;
use checklist_store_core::Identity;
use checklist_store_projects::ReadError;
use checklist_store_runtime::Store;
use checklist_store_runtime::identity::ActivityAuthority;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

pub(super) async fn isolation_repeated_ids_visibility_grants_and_zero_ack() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    seed_two_projects_with_repeated_ids(&env).await;

    let full = env
        .call_changes(&env.worker_a, my_work(None, None, 50))
        .await
        .unwrap();
    assert_eq!(full["scope"]["project_count"], 2, "{full}");
    assert_repeated_task_and_triage_subjects(&full);
    assert_repeated_message_attribution(&full);
    let owner_cursor = assert_visibility_isolation(&env, &full).await;
    assert_zero_implicit_acks(&env.fixture.pool).await;
    assert_grant_changes_reset_cursor(&env).await;
    assert_incarnation_change_resets_cursor(&env, &owner_cursor).await;
    assert_zero_implicit_acks(&env.fixture.pool).await;
}

pub(super) fn my_work<'a>(
    project: Option<&'a str>,
    cursor: Option<&'a str>,
    limit: i64,
) -> ChangesReadQuery<'a> {
    ChangesReadQuery {
        project,
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor,
        start_from: cursor.is_none().then_some("beginning_of_history"),
        limit: Some(limit),
    }
}

fn task_query(cursor: Option<&str>, limit: i64) -> ChangesReadQuery<'_> {
    ChangesReadQuery {
        project: Some(PROJ_A),
        task: Some(SHARED_TASK),
        triage: None,
        scope: Some("task"),
        cursor,
        start_from: cursor.is_none().then_some("beginning_of_history"),
        limit: Some(limit),
    }
}

fn find_change<'a>(reply: &'a Value, proj: &str, kind: &str, entity: &str) -> &'a Value {
    reply["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["project_id"] == proj && c["kind"] == kind && c["source_ref"]["entity_id"] == entity
        })
        .unwrap_or_else(|| panic!("missing ({proj}, {kind}, {entity}) in {reply}"))
}

fn assert_subject(change: &Value, (kind, key, title, proj): (&str, &str, &str, &str)) {
    let s = &change["subject"];
    assert_eq!(
        (&s["kind"], &s["key"], &s["title"], &s["project_id"]),
        (&json!(kind), &json!(key), &json!(title), &json!(proj))
    );
}

fn assert_repeated_task_and_triage_subjects(reply: &Value) {
    assert_subject(
        find_change(reply, PROJ_A, "work_claimed", SHARED_TASK),
        ("task", "PA-1", "Alpha Rocket", PROJ_A),
    );
    assert_subject(
        find_change(reply, PROJ_B, "work_claimed", SHARED_TASK),
        ("task", "PB-1", "Beta Submarine", PROJ_B),
    );
    let tr_a = find_change(reply, PROJ_A, "triage_orchestration_start", SHARED_TRIAGE);
    let tr_b = find_change(reply, PROJ_B, "triage_orchestration_start", SHARED_TRIAGE);
    assert_eq!(tr_a["source_ref"]["entity_kind"], "group");
    assert_eq!(tr_b["source_ref"]["entity_kind"], "group");
    assert_subject(tr_a, ("triage", "PA-T1", "Alpha Triage", PROJ_A));
    assert_subject(tr_b, ("triage", "PB-T1", "Beta Triage", PROJ_B));
}

fn assert_msg_meta(msg: &Value, (cat, actionable, origin, excerpt): (&str, bool, &str, &str)) {
    assert_eq!(
        (
            &msg["category"],
            &msg["actionable"],
            &msg["message"]["origin"],
            &msg["message"]["excerpt"]
        ),
        (
            &json!(cat),
            &json!(actionable),
            &json!(origin),
            &json!(excerpt)
        )
    );
}

fn assert_repeated_message_attribution(reply: &Value) {
    let msg_a = find_change(reply, PROJ_A, "message_saved", SHARED_MSG);
    let msg_b = find_change(reply, PROJ_B, "message_saved", SHARED_MSG);
    assert_msg_meta(
        msg_a,
        ("direction", true, "human_ui", "ALPHA_OWNER_DIRECTION"),
    );
    assert_msg_meta(msg_b, ("note", false, "agent", "BETA_AGENT_NOTE"));
    assert_eq!(msg_a["subject"]["project_id"], PROJ_A);
    assert_eq!(msg_b["subject"]["project_id"], PROJ_B);
}

async fn assert_visibility_isolation(env: &BoundedEnv, worker_reply: &Value) -> String {
    let serialized = worker_reply.to_string();
    assert!(serialized.contains("ALPHA_CONV_VISIBLE"), "{worker_reply}");
    assert!(
        !serialized.contains("BETA_CONV_TOP_SECRET"),
        "hydrate_messages conversation guard must block non-participant even on project-visible message_saved"
    );
    let items = worker_reply["changes"].as_array().unwrap();
    let conv_a = find_change(worker_reply, PROJ_A, "message_saved", SHARED_CONV_MSG);
    assert_eq!(conv_a["message"]["excerpt"], "ALPHA_CONV_VISIBLE");
    assert!(
        !items
            .iter()
            .any(|c| item_references_entity(c, PROJ_B, SHARED_CONV_MSG)),
        "worker_a must get no {PROJ_B} item for repeated conversation message {SHARED_CONV_MSG}: {worker_reply}"
    );
    let worker_b_reply = env
        .call_changes(&env.worker_b, my_work(Some(PROJ_B), None, 50))
        .await
        .unwrap();
    let conv_b = find_change(&worker_b_reply, PROJ_B, "message_saved", SHARED_CONV_MSG);
    assert_eq!(
        conv_b["message"]["excerpt"], "BETA_CONV_TOP_SECRET",
        "participant worker_b must see its own project-visible conversation message: {worker_b_reply}"
    );
    assert!(
        !items.iter().any(|c| c["kind"] == "work_submitted"),
        "leaked owner-only event"
    );
    assert!(
        !items.iter().any(|c| c["kind"] == "review_recorded"),
        "leaked worker_b event"
    );
    assert!(
        items.iter().any(|c| c["kind"] == "review_requested"),
        "missing worker_a event"
    );

    let owner_reply = env
        .call_changes(&env.fixture.owner, task_query(None, 50))
        .await
        .unwrap();
    let owner_items = owner_reply["changes"].as_array().unwrap();
    assert!(owner_items.iter().any(|c| c["kind"] == "work_submitted"));
    assert!(owner_items.iter().any(|c| c["kind"] == "review_recorded"));
    owner_reply["next_cursor"].as_str().unwrap().to_owned()
}

async fn mutate_grant_and_expect_reset(env: &BoundedEnv, sql: &'static str) {
    let page = env
        .call_changes(&env.worker_a, my_work(None, None, 2))
        .await
        .unwrap();
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    assert!(!cursor.contains(PROJ_A) && !cursor.contains(&env.worker_a.issuer_id));
    sqlx::query(sql)
        .bind(PROJ_B)
        .bind(&env.worker_a.issuer_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    assert_read_code(
        env.call_changes(&env.worker_a, my_work(None, Some(&cursor), 2))
            .await,
        "CURSOR_RESET",
    );
}

async fn assert_grant_changes_reset_cursor(env: &BoundedEnv) {
    mutate_grant_and_expect_reset(
        env,
        "UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2",
    )
    .await;
    mutate_grant_and_expect_reset(
        env,
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2",
    )
    .await;
    assert_read_code(
        env.call_changes(&env.worker_a, my_work(Some(PROJ_B), None, 10))
            .await,
        "FORBIDDEN",
    );
    let after = env
        .call_changes(&env.worker_a, my_work(None, None, 50))
        .await
        .unwrap();
    assert_eq!(after["scope"]["project_count"], 1);
    assert!(
        after["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["project_id"] == PROJ_A)
    );
}

async fn assert_incarnation_change_resets_cursor(env: &BoundedEnv, old_owner_cursor: &str) {
    let prev = env.fixture.store.identity();
    let next_id = Identity {
        server_id: prev.server_id,
        incarnation: uuid::Uuid::new_v4(),
    };
    sqlx::query("UPDATE checklist.installation SET incarnation=$1")
        .bind(next_id.incarnation)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let next_store = Store::for_verified_primary(
        env.fixture.pool.clone(),
        next_id,
        checklist_store_admission::proof::AdmissionKey::new(&[53; 32]),
    );
    let (next_svc, _) = crate::identity_fixture::service(&env.fixture.pool, next_id);
    let next_svc = Arc::new(next_svc);
    let stale_auth = ActivityAuthority::new(next_svc.clone(), &env.worker_a.access_token).unwrap();
    assert_read_code(
        next_store
            .activity_changes_anchored(&stale_auth, &env.key, my_work(None, None, 10))
            .await,
        "FORBIDDEN",
    );
    let issuer = &env.fixture.owner.issuer_id;
    let mut envelope = next_svc.reauth_challenge(issuer).await.unwrap().envelope;
    envelope.command_id = uuid::Uuid::new_v4();
    let fresh = next_svc
        .finish_reauth(checklist_store_identity::ReauthenticateFinish {
            issuer_id: issuer.to_owned(),
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: env.fixture.owner_key.sign(&envelope),
        })
        .await
        .unwrap();
    let owner_auth = ActivityAuthority::new(next_svc, &fresh.access_token).unwrap();
    let task_query = task_query(Some(old_owner_cursor), 10);
    assert_read_code(
        next_store
            .activity_changes_anchored(&owner_auth, &env.key, task_query)
            .await,
        "CURSOR_RESET",
    );
}

async fn assert_zero_implicit_acks(pool: &PgPool) {
    let (acked, pending): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.deliveries
             WHERE project_id IN ($1,$2) AND (acknowledged_at IS NOT NULL OR state <> 'queued')),
            (SELECT count(*) FROM checklist.messages
             WHERE project_id IN ($1,$2) AND id=$3 AND pickup_pending)",
    )
    .bind(PROJ_A)
    .bind(PROJ_B)
    .bind(SHARED_MSG)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(acked, 0, "changes_list must never acknowledge deliveries");
    assert_eq!(pending, 2, "changes_list must not clear pickup_pending");
}

fn item_references_entity(change: &Value, proj: &str, entity: &str) -> bool {
    change["project_id"] == proj
        && (change["source_ref"]["entity_id"] == entity
            || change["source_refs"]
                .as_array()
                .is_some_and(|refs| refs.iter().any(|r| r["entity_id"] == entity)))
}

fn assert_read_code(result: Result<Value, ReadError>, expected: &str) {
    let code = match result.expect_err("expected error") {
        ReadError::Auth(e) => e.code(),
        ReadError::Rule(c, _) => c,
    };
    assert_eq!(code, expected);
}
