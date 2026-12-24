//! Latest-checkpoint anchor, interrupted work, absent checkpoint, and triage tests (CL-720).

use super::harness::{
    Cl720Env, SeedCheckpoint, TimedEvent, append_timed_event, expect_rule_err, seed_attempt,
    seed_checkpoint, seed_ticket,
};
use crate::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::ChangesReadQuery;
use serde_json::json;
use sqlx::PgPool;

pub(super) async fn checkpoints_interrupted_work_and_absent_checkpoints() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_ticket(
        &env.fixture.pool,
        PROJECT,
        "task-cp",
        "CL-910",
        "Checkpoint Task",
        "2026-12-18T10:00:00Z",
    )
    .await;

    verify_absent_checkpoints(&env).await;
    let cp2_seq = seed_active_checkpoints_and_verify(&env).await;
    verify_interrupted_work_checkpoint(&env).await;
    verify_triage_checkpoint(&env).await;
    verify_retired_checkpoint_window(&env, cp2_seq).await;
}

async fn verify_absent_checkpoints(env: &Cl720Env) {
    let absent = expect_rule_err(
        env.call(&env.worker_a, task_cp_query("task-cp")).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(absent["anchor"], "latest_checkpoint");
    assert_eq!(absent["reason"], "no_checkpoint_found");
    assert_eq!(
        absent["safe_refresh"]["snapshot_read"]["tool"],
        "task_context"
    );
    assert_eq!(absent["safe_refresh"]["resume_read"]["tool"], "work_resume");

    let absent_mw = expect_rule_err(
        env.call(
            &env.worker_a,
            ChangesReadQuery {
                scope: Some("my_work"),
                start_from: Some("latest_checkpoint"),
                ..ChangesReadQuery::default()
            },
        )
        .await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(absent_mw["reason"], "no_checkpoint_found");
}

async fn seed_active_checkpoints_and_verify(env: &Cl720Env) -> i64 {
    let cp2_seq = seed_active_checkpoints(env).await;
    verify_active_checkpoints(env).await;
    cp2_seq
}

async fn seed_active_checkpoints(env: &Cl720Env) -> i64 {
    let pool = &env.fixture.pool;
    let wa = &env.worker_a.issuer_id;
    seed_attempt(pool, PROJECT, "att-1", "task-cp", wa, "active").await;
    seed_checkpoint(
        pool,
        &SeedCheckpoint {
            project: PROJECT,
            task_id: "task-cp",
            attempt_id: "att-1",
            checkpoint_id: "cp-1",
            actor: wa,
            at: "2026-12-19T10:00:00Z",
        },
    )
    .await;
    append_timed_event(
        pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-cp",
            entity_kind: "task",
            actor: wa,
            kind: "task_edited",
            occurred_at: "2026-12-19T10:05:00Z",
            payload: json!({"task_id": "task-cp"}),
        },
    )
    .await;
    let cp2_seq = seed_checkpoint(
        pool,
        &SeedCheckpoint {
            project: PROJECT,
            task_id: "task-cp",
            attempt_id: "att-1",
            checkpoint_id: "cp-2",
            actor: wa,
            at: "2026-12-19T10:10:00Z",
        },
    )
    .await;
    append_timed_event(
        pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-cp",
            entity_kind: "task",
            actor: &env.worker_b.issuer_id,
            kind: "review_requested",
            occurred_at: "2026-12-19T10:12:00Z",
            payload: json!({"task_id": "task-cp", "review_request_id": "rr-1"}),
        },
    )
    .await;
    cp2_seq
}

async fn verify_active_checkpoints(env: &Cl720Env) {
    let from_cp = env
        .call(&env.worker_a, task_cp_query("task-cp"))
        .await
        .unwrap();
    assert_eq!(from_cp["anchor"]["resolved"], "latest_checkpoint");
    assert_eq!(from_cp["anchor"]["checkpoint_id"], "cp-2");
    assert_eq!(from_cp["anchor"]["attempt_id"], "att-1");
    assert_eq!(from_cp["count"], 1, "{from_cp}");
    assert_eq!(from_cp["changes"][0]["kind"], "review_requested");

    let mw_cp = env
        .call(
            &env.worker_a,
            ChangesReadQuery {
                scope: Some("my_work"),
                start_from: Some("latest_checkpoint"),
                ..ChangesReadQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(mw_cp["anchor"]["checkpoint_id"], "cp-2");
    assert_eq!(mw_cp["count"], 1, "{mw_cp}");
}

async fn verify_interrupted_work_checkpoint(env: &Cl720Env) {
    sqlx::query(
        "UPDATE checklist.attempts SET state='returned', ended_at=clock_timestamp()
         WHERE project_id=$1 AND id='att-1'",
    )
    .bind(PROJECT)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-cp",
            entity_kind: "task",
            actor: &env.worker_b.issuer_id,
            kind: "work_recovered",
            occurred_at: "2026-12-19T10:20:00Z",
            payload: json!({"task_id": "task-cp", "attempt_id": "att-1"}),
        },
    )
    .await;
    let interrupted = env
        .call(&env.worker_b, task_cp_query("task-cp"))
        .await
        .unwrap();
    assert_eq!(interrupted["anchor"]["checkpoint_id"], "cp-2");
    let kinds: Vec<&str> = interrupted["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["review_requested", "work_recovered"]);
}

async fn verify_triage_checkpoint(env: &Cl720Env) {
    seed_triage_with_orchestration(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let triage_q = ChangesReadQuery {
        project: Some(PROJECT),
        triage: Some("triage-cp"),
        start_from: Some("latest_checkpoint"),
        ..ChangesReadQuery::default()
    };
    let uncp = expect_rule_err(
        env.call(&env.worker_a, triage_q).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(uncp["reason"], "no_checkpoint_found");

    sqlx::query(
        "UPDATE checklist.triage_orchestrations
         SET details = jsonb_build_object('last_checkpoint','2026-12-19T11:00:00Z')
         WHERE project_id=$1 AND id='orch-1'",
    )
    .bind(PROJECT)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    let aged = expect_rule_err(
        env.call(&env.worker_a, triage_q).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(aged["reason"], "checkpoint_outside_retained_window");

    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "triage-cp",
            entity_kind: "group",
            actor: &env.worker_a.issuer_id,
            kind: "triage_orchestration_checkpoint",
            occurred_at: "2026-12-19T11:00:00Z",
            payload: json!({"orchestration_id": "orch-1"}),
        },
    )
    .await;
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "triage-cp",
            entity_kind: "group",
            actor: &env.worker_a.issuer_id,
            kind: "triage_member_added",
            occurred_at: "2026-12-19T11:05:00Z",
            payload: json!({"triage_id": "triage-cp"}),
        },
    )
    .await;
    let tr_cp = env.call(&env.worker_a, triage_q).await.unwrap();
    assert_eq!(tr_cp["anchor"]["resolved"], "latest_checkpoint");
    assert_eq!(tr_cp["count"], 1, "{tr_cp}");
    assert_eq!(tr_cp["changes"][0]["kind"], "triage_member_added");
}

async fn verify_retired_checkpoint_window(env: &Cl720Env, cp2_seq: i64) {
    sqlx::query("UPDATE checklist.installation SET event_floor = $1")
        .bind(cp2_seq + 1)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let retired = expect_rule_err(
        env.call(&env.worker_a, task_cp_query("task-cp")).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(retired["reason"], "checkpoint_outside_retained_window");
}

fn task_cp_query(task: &str) -> ChangesReadQuery<'_> {
    ChangesReadQuery {
        project: Some(PROJECT),
        task: Some(task),
        start_from: Some("latest_checkpoint"),
        ..ChangesReadQuery::default()
    }
}

async fn seed_triage_with_orchestration(pool: &PgPool, session: &str) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,created_at,updated_at)
         VALUES($1,'triage-cp','CL-T90',1,'Checkpoint Triage',
                '2026-12-19T10:50:00Z'::timestamptz,'2026-12-19T10:50:00Z'::timestamptz)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
            (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at,details)
         VALUES($1,'orch-1',1,'triage-cp',$2,1,'active','2026-12-19T10:55:00Z'::timestamptz,'{}'::jsonb)",
    )
    .bind(PROJECT)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}
