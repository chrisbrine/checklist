//! Pass 40 (CL-869): Prove that a refused ticket retention scan (`STORE_UNAVAILABLE`)
//! loses nothing and that subsequent scan turns complete all due ticket cleanup cleanly.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records::save_closed_policy;
use identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

const SWEEP_ID: &str = "ticket-retention-sweep";

async fn init_retention_fixture() -> Fixture {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    for project in [PROJECT, OTHER_PROJECT] {
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
            .bind(project)
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES ($1,'epic-cl869','EP-1',1,'CL-869 fixture')",
        )
        .bind(project)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             VALUES ($1,'st-open','Open','queued',1,1),($1,'st-done','Done','done',1,2)",
        )
        .bind(project)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
    let mut tx = fixture.pool.begin().await.unwrap();
    save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fixture
}

async fn seed_closed_ticket(pool: &PgPool, id: &str, key: &str, with_object: bool) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,$3,1,'epic-cl869','st-done','CL-869 ticket','ready',
                 clock_timestamp(),clock_timestamp(),clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(id)
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
    if with_object {
        seed_ticket_object(pool, id).await;
    }
}

async fn seed_ticket_object(pool: &PgPool, task_id: &str) {
    let object_id = Uuid::new_v4();
    let att_id = format!("att-{task_id}");
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,
             created_at,updated_at)
         VALUES ($1,$1,$2,$3,'attachment',1,1,'fixture','cl869/'||$4,'managed',$4||'.bin',
                 6,sha256('cl869'::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(object_id)
    .bind(PROJECT)
    .bind(task_id)
    .bind(&att_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,
             availability,sha256,size,created_at)
         VALUES ($1,$2,1,$3,$2,$2||'.bin','managed','available',
                 sha256('cl869'::bytea),6,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(&att_id)
    .bind(task_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
             project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'original',$3,$4,true)",
    )
    .bind(object_id)
    .bind(&att_id)
    .bind(PROJECT)
    .bind(task_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_sweep_at_project(pool: &PgPool, project: &str) {
    let details = json!({
        "project": project,
        "ticket": null,
        "preview": null,
        "tickets_complete": false,
    });
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,created_at,details)
         VALUES ($1,$1,1,clock_timestamp(),$2)",
    )
    .bind(SWEEP_ID)
    .bind(details)
    .execute(pool)
    .await
    .unwrap();
}

async fn read_sweep(pool: &PgPool) -> (i64, Value) {
    sqlx::query_as(
        "SELECT revision::bigint, details::jsonb
         FROM checklist.internal_receipts
         WHERE id=$1 AND family=$1",
    )
    .bind(SWEEP_ID)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn has_done_evidence_job(pool: &PgPool, task_id: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT FROM checklist.storage_jobs
            WHERE project_id=$1 AND task_id=$2
              AND kind='ticket_object_delete' AND cause='done_evidence')",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn has_cleanup_pass(pool: &PgPool, task_id: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT FROM checklist.storage_jobs
            WHERE project_id=$1 AND task_id=$2 AND kind='ticket_cleanup_pass')",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn cancel_blocked_query_and_release(
    pool: &PgPool,
    blocker: Transaction<'static, Postgres>,
    pattern: &str,
) {
    let mut canceled = false;
    for _ in 0..300 {
        let rows: Vec<bool> = sqlx::query_scalar(
            "SELECT pg_cancel_backend(pid)
             FROM pg_stat_activity
             WHERE datname = current_database()
               AND pid <> pg_backend_pid()
               AND state = 'active'
               AND wait_event_type = 'Lock'
               AND query LIKE $1",
        )
        .bind(pattern)
        .fetch_all(pool)
        .await
        .unwrap();
        if rows.into_iter().any(|ok| ok) {
            canceled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        canceled,
        "timed out waiting to cancel blocked query {pattern}"
    );
    wait_until_query_gone(pool, pattern).await;
    blocker.rollback().await.unwrap();
}

async fn wait_until_query_gone(pool: &PgPool, pattern: &str) {
    for _ in 0..200 {
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*)
             FROM pg_stat_activity
             WHERE datname = current_database()
               AND pid <> pg_backend_pid()
               AND state = 'active'
               AND query LIKE $1",
        )
        .bind(pattern)
        .fetch_one(pool)
        .await
        .unwrap();
        if active == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("canceled query {pattern} remained active");
}

#[tokio::test]
async fn due_page_cancel_preserves_sweep_and_next_scan_completes() {
    let fixture = init_retention_fixture().await;
    seed_closed_ticket(&fixture.pool, "cl869-t1", "CL-8691", true).await;
    seed_closed_ticket(&fixture.pool, "cl869-t2", "CL-8692", false).await;
    seed_sweep_at_project(&fixture.pool, PROJECT).await;

    let mut blocker = fixture.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.tickets IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();

    let (turn, ()) = tokio::join!(
        fixture.store.retention_scan_turn(),
        cancel_blocked_query_and_release(&fixture.pool, blocker, "%closed_purge_enabled%"),
    );
    let error = turn.expect_err("canceled due_ticket_page must refuse the scan");
    assert_eq!(error.code(), "STORE_UNAVAILABLE");
    assert_eq!(error.sqlstate(), Some("57014"));

    let (rev_after_refusal, sweep_after_refusal) = read_sweep(&fixture.pool).await;
    assert_eq!(rev_after_refusal, 1, "refused due.sql must not save_sweep");
    assert_eq!(sweep_after_refusal["project"], PROJECT);
    assert_eq!(sweep_after_refusal["tickets_complete"], false);
    assert!(sweep_after_refusal["ticket"].is_null());
    assert!(!has_done_evidence_job(&fixture.pool, "cl869-t1").await);
    assert!(!has_done_evidence_job(&fixture.pool, "cl869-t2").await);

    fixture.store.retention_scan_turn().await.unwrap();
    let (rev_after_retry, sweep_after_retry) = read_sweep(&fixture.pool).await;
    assert_eq!(rev_after_retry, 2);
    assert_eq!(sweep_after_retry["tickets_complete"], true);
    assert_eq!(sweep_after_retry["ticket"], "cl869-t2");
    assert!(has_done_evidence_job(&fixture.pool, "cl869-t1").await);
    assert!(has_done_evidence_job(&fixture.pool, "cl869-t2").await);
    assert!(has_cleanup_pass(&fixture.pool, "cl869-t1").await);
    assert!(has_cleanup_pass(&fixture.pool, "cl869-t2").await);
}

#[tokio::test]
async fn per_ticket_cancel_does_not_starve_siblings_and_next_round_finishes_it() {
    let fixture = init_retention_fixture().await;
    seed_closed_ticket(&fixture.pool, "cl869-a", "CL-8693", true).await;
    seed_closed_ticket(&fixture.pool, "cl869-b", "CL-8694", false).await;
    seed_sweep_at_project(&fixture.pool, PROJECT).await;

    let mut blocker = fixture.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.objects IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();

    let (turn, ()) = tokio::join!(
        fixture.store.retention_scan_turn(),
        cancel_blocked_query_and_release(&fixture.pool, blocker, "%bucket_role='managed'%"),
    );
    let error = turn.expect_err("canceled closed_turn must surface STORE_UNAVAILABLE");
    assert_eq!(error.code(), "STORE_UNAVAILABLE");
    assert_eq!(error.sqlstate(), Some("57014"));

    assert!(!has_done_evidence_job(&fixture.pool, "cl869-a").await);
    assert!(has_done_evidence_job(&fixture.pool, "cl869-b").await);

    for _ in 0..4 {
        fixture.store.retention_scan_turn().await.unwrap();
    }
    assert!(has_done_evidence_job(&fixture.pool, "cl869-a").await);
    assert!(has_cleanup_pass(&fixture.pool, "cl869-a").await);
    assert!(has_cleanup_pass(&fixture.pool, "cl869-b").await);
}

#[tokio::test]
async fn per_ticket_lock_timeout_holds_cursor_and_next_turn_completes() {
    let fixture = init_retention_fixture().await;
    seed_closed_ticket(&fixture.pool, "cl869-lock", "CL-8695", false).await;
    seed_sweep_at_project(&fixture.pool, PROJECT).await;

    let mut blocker = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "SELECT project_id FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .fetch_one(&mut *blocker)
    .await
    .unwrap();

    let error = fixture
        .store
        .retention_scan_turn()
        .await
        .expect_err("held removal fence must refuse with lock_timeout");
    blocker.rollback().await.unwrap();

    assert_eq!(error.code(), "STORE_UNAVAILABLE");
    assert_eq!(error.sqlstate(), Some("55P03"));
    let (_, sweep_after_lock) = read_sweep(&fixture.pool).await;
    assert_eq!(sweep_after_lock["project"], PROJECT);
    assert_eq!(sweep_after_lock["tickets_complete"], false);
    assert!(sweep_after_lock["ticket"].is_null());
    assert!(!has_done_evidence_job(&fixture.pool, "cl869-lock").await);

    fixture.store.retention_scan_turn().await.unwrap();
    assert!(has_done_evidence_job(&fixture.pool, "cl869-lock").await);
    assert!(has_cleanup_pass(&fixture.pool, "cl869-lock").await);
}
