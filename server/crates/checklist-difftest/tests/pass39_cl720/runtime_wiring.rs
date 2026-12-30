//! End-to-end runtime tests wiring `my_work`, `task_context`, and `work_resume` continuations (CL-720).

use super::harness::{Cl720Env, TimedEvent, append_timed_event, seed_attempt, seed_ticket};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::ChangesReadQuery;
use serde_json::{Value, json};

pub(super) async fn runtime_reads_emit_redeemable_snapshot_continuations() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_runtime_fixtures(&env).await;
    let snapshots = fetch_runtime_snapshots(&env).await;
    for (reply, origin) in [
        (&snapshots.my_work, "my_work"),
        (&snapshots.task_ctx, "task_context"),
        (&snapshots.ticket_resume, "work_resume"),
        (&snapshots.triage_resume, "work_resume"),
    ] {
        assert_continuation_shape(reply, origin);
    }
    seed_post_snapshot_runtime_events(&env).await;
    redeem_runtime_snapshots(&env, &snapshots).await;
}

struct RuntimeSnapshots {
    my_work: Value,
    task_ctx: Value,
    ticket_resume: Value,
    triage_resume: Value,
}

async fn fetch_runtime_snapshots(env: &Cl720Env) -> RuntimeSnapshots {
    let svc = &env.fixture.service;
    let tok = &env.worker_a.access_token;
    let key = Some(&env.key);
    let my_work = svc
        .my_work_with_cursor(tok, &json!({"project_id": PROJECT}), &[87; 32], key)
        .await
        .unwrap();
    let task_ctx = svc
        .workflow_read_with_cursor(
            tok,
            Some(PROJECT),
            "task_context",
            &json!({"task_id": "task-rt"}),
            key,
        )
        .await
        .unwrap();
    let ticket_resume = svc
        .workflow_read_with_cursor(
            tok,
            Some(PROJECT),
            "work_resume",
            &json!({"task_id": "task-rt"}),
            key,
        )
        .await
        .unwrap();
    let triage_resume = svc
        .workflow_read_with_cursor(
            tok,
            Some(PROJECT),
            "work_resume",
            &json!({"triage_id": "triage-rt"}),
            key,
        )
        .await
        .unwrap();
    RuntimeSnapshots {
        my_work,
        task_ctx,
        ticket_resume,
        triage_resume,
    }
}

async fn redeem_runtime_snapshots(env: &Cl720Env, s: &RuntimeSnapshots) {
    redeem_and_assert(env, &s.my_work, "my_work", None, None, "work_submitted").await;
    redeem_and_assert(
        env,
        &s.task_ctx,
        "task_context",
        Some("task-rt"),
        None,
        "work_submitted",
    )
    .await;
    redeem_and_assert(
        env,
        &s.ticket_resume,
        "work_resume",
        Some("task-rt"),
        None,
        "work_submitted",
    )
    .await;
    redeem_and_assert(
        env,
        &s.triage_resume,
        "work_resume",
        None,
        Some("triage-rt"),
        "triage_member_added",
    )
    .await;
}

pub(super) async fn seed_task_triage_fixtures(
    env: &Cl720Env,
    (task_id, key, title): (&str, &str, &str),
    (attempt_id, triage_id, triage_key): (&str, &str, &str),
) {
    let pool = &env.fixture.pool;
    seed_ticket(pool, PROJECT, task_id, key, title, "2026-12-18T12:00:00Z").await;
    seed_attempt(
        pool,
        PROJECT,
        attempt_id,
        task_id,
        &env.worker_a.issuer_id,
        "active",
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,created_at,updated_at)
         VALUES($1,$2,$3,1,'Continuation Triage',
                '2026-12-18T12:00:00Z'::timestamptz,'2026-12-18T12:00:00Z'::timestamptz)",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .bind(triage_key)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn seed_post_snapshot_events(env: &Cl720Env, task_id: &str, triage_id: &str) {
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: task_id,
            entity_kind: "task",
            actor: &env.worker_a.issuer_id,
            kind: "work_submitted",
            occurred_at: "2026-12-19T15:00:00Z",
            payload: json!({"task_id": task_id, "manifest_id": format!("man-{task_id}")}),
        },
    )
    .await;
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: triage_id,
            entity_kind: "group",
            actor: &env.worker_a.issuer_id,
            kind: "triage_member_added",
            occurred_at: "2026-12-19T15:01:00Z",
            payload: json!({"triage_id": triage_id}),
        },
    )
    .await;
}

async fn seed_runtime_fixtures(env: &Cl720Env) {
    seed_task_triage_fixtures(
        env,
        ("task-rt", "CL-940", "Runtime Continuation Task"),
        ("att-rt", "triage-rt", "CL-T94"),
    )
    .await;
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-rt",
            entity_kind: "task",
            actor: &env.worker_a.issuer_id,
            kind: "work_claimed",
            occurred_at: "2026-12-18T12:05:00Z",
            payload: json!({"task_id": "task-rt", "attempt_id": "att-rt"}),
        },
    )
    .await;
}

async fn seed_post_snapshot_runtime_events(env: &Cl720Env) {
    seed_post_snapshot_events(env, "task-rt", "triage-rt").await;
}

fn assert_continuation_shape(reply: &Value, expected_origin: &str) {
    let cont = &reply["changes_continuation"];
    assert_eq!(cont["available"], true, "{reply}");
    assert_eq!(cont["origin"], expected_origin, "{cont}");
    assert_eq!(cont["tool"], "changes_list");
    assert_eq!(cont["anchor"], "current_snapshot");
    assert!(cont["cursor"].as_str().is_some_and(|c| !c.is_empty()));
    assert!(!cont.to_string().contains("\"seq\""));
}

async fn redeem_and_assert(
    env: &Cl720Env,
    reply: &Value,
    expected_origin: &str,
    task: Option<&str>,
    triage: Option<&str>,
    expected_kind: &str,
) {
    let cursor = reply["changes_continuation"]["cursor"].as_str().unwrap();
    let scope = if task.is_none() && triage.is_none() {
        Some("my_work")
    } else {
        None
    };
    let auth = env.auth(&env.worker_a);
    let page = env
        .fixture
        .store
        .activity_changes_anchored(
            &auth,
            &env.key,
            ChangesReadQuery {
                project: Some(PROJECT),
                task,
                triage,
                scope,
                cursor: Some(cursor),
                start_from: Some("last_resume"),
                limit: Some(20),
            },
        )
        .await
        .unwrap();
    assert_eq!(page["anchor"]["cursor_origin"], expected_origin, "{page}");
    assert_eq!(page["anchor"]["resolved"], "last_resume", "{page}");
    assert_eq!(page["count"], 1, "{page}");
    assert_eq!(page["changes"][0]["kind"], expected_kind, "{page}");
}
