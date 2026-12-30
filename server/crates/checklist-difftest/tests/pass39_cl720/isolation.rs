//! Missing resume, expiry, grant-reset, cross-caller isolation, and zero-ack tests (CL-720).

use super::harness::{Cl720Env, TimedEvent, append_timed_event, expect_rule_err, seed_ticket};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use checklist_store_activity::{SnapshotWindow, mint_changes_cursor};
use checklist_store_activity_service::activity::{
    ChangesCursorOrigin, ChangesReadQuery, ChangesScopeTarget,
};
use serde_json::json;

pub(super) async fn missing_resume_expired_cursors_changed_grants_and_zero_side_effects() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_ticket(
        &env.fixture.pool,
        PROJECT,
        "task-iso",
        "CL-930",
        "Isolation Task",
        "2026-12-18T12:00:00Z",
    )
    .await;
    let delivery_id = seed_queued_delivery(&env).await;

    verify_missing_resume_position(&env).await;
    let target = ChangesScopeTarget::Task {
        project_id: PROJECT,
        task_id: "task-iso",
    };
    let cur_a = verify_lost_reply_and_reader_isolation(&env, target).await;
    verify_cross_caller_and_cross_scope_reset(&env, &cur_a).await;
    verify_expired_cursor_reset(&env, target).await;
    verify_grant_change_reset(&env, &cur_a).await;
    assert_zero_delivery_ack(&env, &delivery_id).await;
}

async fn verify_missing_resume_position(env: &Cl720Env) {
    let missing = expect_rule_err(
        env.call(&env.worker_a, last_resume_query(None, None)).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(missing["anchor"], "last_resume");
    assert_eq!(missing["reason"], "missing_resume_position");
    assert!(missing["client_retention"].as_str().is_some());
    assert_eq!(
        missing["safe_refresh"]["resume_read"]["tool"],
        "work_resume"
    );
}

async fn verify_lost_reply_and_reader_isolation(
    env: &Cl720Env,
    target: ChangesScopeTarget<'_>,
) -> String {
    let cont_a = env
        .mint_continuation(
            &env.worker_a,
            Some(PROJECT),
            target,
            ChangesCursorOrigin::WorkResume,
        )
        .await;
    let cont_b = env
        .mint_continuation(
            &env.worker_b,
            Some(PROJECT),
            target,
            ChangesCursorOrigin::WorkResume,
        )
        .await;
    let cur_a = cont_a["cursor"].as_str().unwrap().to_owned();
    let cur_b = cont_b["cursor"].as_str().unwrap();

    for (kind, at) in [
        ("work_claimed", "2026-12-19T14:00:00Z"),
        ("work_submitted", "2026-12-19T14:01:00Z"),
    ] {
        append_timed_event(
            &env.fixture.pool,
            &TimedEvent {
                project: PROJECT,
                entity_id: "task-iso",
                entity_kind: "task",
                actor: &env.worker_a.issuer_id,
                kind,
                occurred_at: at,
                payload: json!({"task_id": "task-iso"}),
            },
        )
        .await;
    }

    let first_try = env
        .call(&env.worker_a, last_resume_query(Some(&cur_a), Some(1)))
        .await
        .unwrap();
    let lost_reply_retry = env
        .call(&env.worker_a, last_resume_query(Some(&cur_a), Some(1)))
        .await
        .unwrap();
    assert_eq!(first_try["changes"], lost_reply_retry["changes"]);
    assert_eq!(first_try["has_more"], true);

    let b_view = env
        .call(&env.worker_b, last_resume_query(Some(cur_b), None))
        .await
        .unwrap();
    assert_eq!(b_view["count"], 2, "{b_view}");
    cur_a
}

async fn verify_cross_caller_and_cross_scope_reset(env: &Cl720Env, cur_a: &str) {
    let cross_caller = expect_rule_err(
        env.call(
            &env.worker_b,
            ChangesReadQuery {
                project: Some(PROJECT),
                task: Some("task-iso"),
                cursor: Some(cur_a),
                ..ChangesReadQuery::default()
            },
        )
        .await,
        "CURSOR_RESET",
    );
    assert_eq!(cross_caller["reason"], "cursor_expired_or_invalid");
    let cross_scope = expect_rule_err(
        env.call(
            &env.worker_a,
            ChangesReadQuery {
                scope: Some("my_work"),
                cursor: Some(cur_a),
                ..ChangesReadQuery::default()
            },
        )
        .await,
        "CURSOR_RESET",
    );
    assert_eq!(
        cross_scope["safe_refresh"]["snapshot_read"]["tool"],
        "my_work"
    );
}

async fn verify_expired_cursor_reset(env: &Cl720Env, target: ChangesScopeTarget<'_>) {
    let (floor, head, epoch, now): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT event_floor, event_head, event_window_epoch,
                floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint
         FROM checklist.installation",
    )
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    let cov = env.authorize_coverage(&env.worker_a, Some(PROJECT)).await;
    let expired_token = mint_changes_cursor(
        &env.key,
        &cov.binding(env.fixture.store.identity()),
        target,
        SnapshotWindow {
            floor,
            head,
            epoch,
            now: now - 86_401,
        },
        ChangesCursorOrigin::WorkResume,
    )
    .unwrap();
    let expired_err = expect_rule_err(
        env.call(&env.worker_a, last_resume_query(Some(&expired_token), None))
            .await,
        "CURSOR_RESET",
    );
    assert_eq!(expired_err["reason"], "cursor_expired_or_invalid");
    assert_eq!(expired_err["anchor"], "last_resume");
}

async fn verify_grant_change_reset(env: &Cl720Env, live_cur: &str) {
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    let grant_err = expect_rule_err(
        env.call(&env.worker_a, last_resume_query(Some(live_cur), None))
            .await,
        "CURSOR_RESET",
    );
    assert_eq!(grant_err["reason"], "cursor_expired_or_invalid");
}

async fn assert_zero_delivery_ack(env: &Cl720Env, delivery_id: &str) {
    let (acked, state, pending): (Option<String>, String, bool) = sqlx::query_as(
        "SELECT d.acknowledged_at::text, d.state, m.pickup_pending
         FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(PROJECT)
    .bind(delivery_id)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    assert!(
        acked.is_none(),
        "changes_list must never acknowledge deliveries"
    );
    assert_eq!(state, "queued");
    assert!(pending, "changes_list must never clear pickup_pending");
}

fn last_resume_query(cursor: Option<&str>, limit: Option<i64>) -> ChangesReadQuery<'_> {
    ChangesReadQuery {
        project: Some(PROJECT),
        task: Some("task-iso"),
        cursor,
        start_from: Some("last_resume"),
        limit,
        ..ChangesReadQuery::default()
    }
}

async fn seed_queued_delivery(env: &Cl720Env) -> String {
    let msg_id = "msg-cl720-iso";
    let del_id = "del-cl720-iso";
    sqlx::query(
        "INSERT INTO checklist.messages
            (project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,requires_action,pickup_pending,created_at)
         VALUES($1,$2,1,'task-iso','system','system','service','direction','all',
                'Check isolation',true,true,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(msg_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries
            (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
             state,external_outcome,created_at)
         VALUES($1,$2,1,$3,$4,1,'queued','never_dispatched',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(del_id)
    .bind(msg_id)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    del_id.into()
}
