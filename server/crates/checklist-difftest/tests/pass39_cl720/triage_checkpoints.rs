//! Real `triage_orchestrate` checkpoint anchor tests covering start, checkpoint,
//! resume, takeover, finish, fenced orchestrations, and retired windows (CL-720).

use crate::suite_pass39_cl720::harness::{Cl720Env, TimedEvent, append_timed_event, expect_rule_err, seed_ticket};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::ChangesReadQuery;
use checklist_store_identity::Credentials;
use checklist_store_project_service::triages;
use checklist_store_triage::WorkAttribution;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) async fn verify_real_triage_orchestration_checkpoints(env: &Cl720Env) {
    env.revoke_other_project(&env.worker_b).await;
    let triage_id = create_member_triage(env, &env.worker_b, "Live CP Triage", "task-tr-1").await;
    verify_fresh_start_has_no_checkpoint(env, &triage_id).await;
    let cp_orch_id = verify_real_checkpoint_and_post_event(env, &triage_id).await;
    let wb_g2 = verify_resume_keeps_checkpoint(env, &triage_id, &cp_orch_id).await;
    verify_takeover_and_finish_keep_checkpoint(env, &triage_id, &cp_orch_id, &wb_g2).await;
    verify_fenced_triage_checkpoint_under_my_work(env, &wb_g2).await;
    verify_retired_triage_checkpoint_window(env, &triage_id).await;
}

async fn verify_fresh_start_has_no_checkpoint(env: &Cl720Env, triage_id: &str) {
    orchestrate(&env.fixture.pool, &env.worker_b, triage_id, "start", None).await;
    let tr_err = expect_rule_err(
        env.call(&env.worker_b, triage_cp_query(triage_id)).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(tr_err["reason"], "no_checkpoint_found", "{tr_err}");

    let mw_err = expect_rule_err(
        env.call(&env.worker_b, my_work_cp_query()).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(mw_err["reason"], "no_checkpoint_found", "{mw_err}");
}

async fn verify_real_checkpoint_and_post_event(env: &Cl720Env, triage_id: &str) -> String {
    orchestrate(
        &env.fixture.pool,
        &env.worker_b,
        triage_id,
        "checkpoint",
        Some(("progress", "Wave 1 checkpoint")),
    )
    .await;
    let at = now_iso(&env.fixture.pool).await;
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: triage_id,
            entity_kind: "group",
            actor: &env.worker_b.issuer_id,
            kind: "triage_member_added",
            occurred_at: &at,
            payload: json!({"triage_id": triage_id}),
        },
    )
    .await;

    let tr_cp = env
        .call(&env.worker_b, triage_cp_query(triage_id))
        .await
        .unwrap();
    assert_eq!(tr_cp["anchor"]["resolved"], "latest_checkpoint", "{tr_cp}");
    assert_eq!(tr_cp["count"], 1, "{tr_cp}");
    assert_eq!(tr_cp["changes"][0]["kind"], "triage_member_added");
    let orch_id = tr_cp["anchor"]["checkpoint_id"]
        .as_str()
        .expect("checkpoint_id")
        .to_owned();

    let mw_cp = env.call(&env.worker_b, my_work_cp_query()).await.unwrap();
    assert_eq!(mw_cp["anchor"]["checkpoint_id"], orch_id, "{mw_cp}");
    assert_eq!(mw_cp["count"], 1, "{mw_cp}");
    orch_id
}

async fn verify_resume_keeps_checkpoint(
    env: &Cl720Env,
    triage_id: &str,
    cp_orch_id: &str,
) -> Credentials {
    let pool = &env.fixture.pool;
    let wb_g2 = env.reenroll_worker("cl720-worker-b").await;
    orchestrate(
        pool,
        &wb_g2,
        triage_id,
        "resume",
        Some(("reason", "Rebound after restart")),
    )
    .await;
    shift_non_checkpoint_times(pool, triage_id, cp_orch_id, 10).await;
    let after_resume = env.call(&wb_g2, triage_cp_query(triage_id)).await.unwrap();
    assert_eq!(after_resume["anchor"]["checkpoint_id"], cp_orch_id);
    assert!(
        has_kind(&after_resume, "triage_orchestration_rebound"),
        "{after_resume}"
    );
    wb_g2
}

async fn verify_takeover_and_finish_keep_checkpoint(
    env: &Cl720Env,
    triage_id: &str,
    cp_orch_id: &str,
    wb_g2: &Credentials,
) {
    let pool = &env.fixture.pool;
    orchestrate(
        pool,
        &env.worker_a,
        triage_id,
        "takeover",
        Some(("reason", "Handover after 20m")),
    )
    .await;
    shift_non_checkpoint_times(pool, triage_id, cp_orch_id, 20).await;
    orchestrate(pool, &env.worker_a, triage_id, "finish", None).await;
    shift_non_checkpoint_times(pool, triage_id, cp_orch_id, 30).await;

    let after_finish = env
        .call(&env.worker_a, triage_cp_query(triage_id))
        .await
        .unwrap();
    assert_eq!(after_finish["anchor"]["checkpoint_id"], cp_orch_id);
    assert!(has_kind(&after_finish, "triage_orchestration_takeover"));
    assert!(has_kind(&after_finish, "triage_orchestration_finish"));

    let wb_ended_mw = env.call(wb_g2, my_work_cp_query()).await.unwrap();
    assert_eq!(wb_ended_mw["anchor"]["checkpoint_id"], cp_orch_id);
}

async fn verify_fenced_triage_checkpoint_under_my_work(env: &Cl720Env, wb_g2: &Credentials) {
    let pool = &env.fixture.pool;
    let fenced_id = create_member_triage(env, wb_g2, "Fenced CP Triage", "task-tr-2").await;
    orchestrate(pool, wb_g2, &fenced_id, "start", None).await;
    orchestrate(
        pool,
        wb_g2,
        &fenced_id,
        "checkpoint",
        Some(("progress", "Before fence")),
    )
    .await;
    let fenced_orch_id: String = sqlx::query_scalar(
        "UPDATE checklist.triage_orchestrations
         SET revision = revision + 1, state = 'fenced', ended_at = clock_timestamp()
         WHERE project_id = $1 AND triage_id = $2 AND ended_at IS NULL
         RETURNING id::text",
    )
    .bind(PROJECT)
    .bind(&fenced_id)
    .fetch_one(pool)
    .await
    .unwrap();
    append_post_fence_events(pool, &fenced_id, &env.worker_a.issuer_id).await;

    let tr_fenced = env.call(wb_g2, triage_cp_query(&fenced_id)).await.unwrap();
    assert_eq!(tr_fenced["anchor"]["checkpoint_id"], fenced_orch_id);
    assert!(has_kind(&tr_fenced, "triage_member_added"), "{tr_fenced}");

    let mw_fenced = env.call(wb_g2, my_work_cp_query()).await.unwrap();
    assert_eq!(mw_fenced["anchor"]["resolved"], "latest_checkpoint");
    assert_eq!(mw_fenced["anchor"]["checkpoint_id"], fenced_orch_id);
    assert!(has_kind(&mw_fenced, "policy_updated"), "{mw_fenced}");
}

async fn append_post_fence_events(pool: &PgPool, fenced_id: &str, actor: &str) {
    let at = now_iso(pool).await;
    let items = [
        (
            fenced_id,
            "group",
            "triage_member_added",
            json!({"triage_id": fenced_id}),
        ),
        (
            PROJECT,
            "project",
            "policy_updated",
            json!({"after_fence": true}),
        ),
    ];
    for (entity_id, entity_kind, kind, payload) in items {
        append_timed_event(
            pool,
            &TimedEvent {
                project: PROJECT,
                entity_id,
                entity_kind,
                actor,
                kind,
                occurred_at: &at,
                payload,
            },
        )
        .await;
    }
}

async fn verify_retired_triage_checkpoint_window(env: &Cl720Env, triage_id: &str) {
    let head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.installation SET event_floor = $1")
        .bind(head)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let retired = expect_rule_err(
        env.call(&env.worker_a, triage_cp_query(triage_id)).await,
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(retired["reason"], "checkpoint_outside_retained_window");
}

async fn shift_non_checkpoint_times(pool: &PgPool, triage_id: &str, cp_orch_id: &str, mins: i32) {
    let shift = format!("{mins} minutes");
    sqlx::query(
        "UPDATE checklist.triage_orchestrations
         SET ended_at = COALESCE(ended_at, clock_timestamp()) + $4::interval,
             details = details || jsonb_build_object(
                 'last_checkpoint',
                 COALESCE((details->>'last_checkpoint')::timestamptz, clock_timestamp()) + $4::interval
             )
         WHERE project_id = $1 AND triage_id = $2 AND id = $3",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .bind(cp_orch_id)
    .bind(&shift)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.triage_orchestrations
         SET started_at = started_at + $4::interval,
             ended_at = CASE WHEN ended_at IS NOT NULL THEN ended_at + $4::interval END,
             details = details || jsonb_build_object(
                 'last_checkpoint',
                 COALESCE((details->>'last_checkpoint')::timestamptz, clock_timestamp()) + $4::interval
             )
         WHERE project_id = $1 AND triage_id = $2 AND id <> $3",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .bind(cp_orch_id)
    .bind(&shift)
    .execute(pool)
    .await
    .unwrap();
}

async fn create_member_triage(
    env: &Cl720Env,
    creds: &Credentials,
    name: &str,
    task_id: &str,
) -> String {
    let pool = &env.fixture.pool;
    let created = run_triage_cmd(pool, creds, "triage_create", &json!({"name": name})).await;
    let triage_id = created["id"].as_str().expect("triage id").to_owned();
    let key = format!("CL-TR-{task_id}");
    seed_ticket(pool, PROJECT, task_id, &key, name, "2026-12-24T09:00:00Z").await;
    sqlx::query(
        "INSERT INTO checklist.triage_memberships
            (project_id,id,revision,triage_id,task_id,joined_at)
         VALUES($1,$2,1,$3,$4,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(format!("mem-{task_id}"))
    .bind(&triage_id)
    .bind(task_id)
    .execute(pool)
    .await
    .unwrap();
    triage_id
}

async fn orchestrate(
    pool: &PgPool,
    creds: &Credentials,
    triage_id: &str,
    action: &str,
    extra: Option<(&str, &str)>,
) {
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut args = json!({"triage_id": triage_id, "action": action, "expected_revision": rev});
    if let Some((k, v)) = extra {
        args[k] = json!(v);
    }
    run_triage_cmd(pool, creds, "triage_orchestrate", &args).await;
}

async fn run_triage_cmd(pool: &PgPool, creds: &Credentials, method: &str, args: &Value) -> Value {
    let mut tx = pool.begin().await.unwrap();
    let generation: i64 = creds.issuer_generation.parse().unwrap();
    let attr = WorkAttribution {
        principal: &creds.issuer_id,
        session: Some((&creds.issuer_id, generation)),
        owner_proof: None,
    };
    let work = triages::fixture::command(
        &mut tx,
        method,
        PROJECT,
        args,
        &json!({}),
        (attr, &Uuid::new_v4().to_string()),
    )
    .await
    .unwrap();
    let out = work.outcome;
    checklist_store_events::finish_transaction(tx, work.events, work.wake_jobs)
        .await
        .unwrap();
    out
}

fn triage_cp_query(triage_id: &str) -> ChangesReadQuery<'_> {
    ChangesReadQuery {
        project: Some(PROJECT),
        triage: Some(triage_id),
        start_from: Some("latest_checkpoint"),
        ..ChangesReadQuery::default()
    }
}

fn my_work_cp_query() -> ChangesReadQuery<'static> {
    ChangesReadQuery {
        scope: Some("my_work"),
        start_from: Some("latest_checkpoint"),
        ..ChangesReadQuery::default()
    }
}

async fn now_iso(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

fn has_kind(reply: &Value, kind: &str) -> bool {
    reply["changes"]
        .as_array()
        .is_some_and(|items| items.iter().any(|c| c["kind"] == kind))
}
