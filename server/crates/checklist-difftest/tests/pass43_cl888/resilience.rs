use super::fixture::{
    AGED_HOURS, CommandSeed, cancel_waiting_query, init_purge_fixture, insert_command,
    insert_payload, read_sweep, seed_note, seed_sweep_at_project, seed_ticket_at,
};
use super::identity_fixture::{OWNER_PRINCIPAL, PROJECT};
use super::table_gate::table_waits;
use serde_json::json;
use sqlx::PgPool;

const PAGE_SCAN_MARK: &str = "One bounded primary-key page of commands";
const CATCHUP_MARK: &str = "Receipts whose command row or linked operation changed";

async fn seed_bulk_commands(pool: &PgPool, count: i64) {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,receipt_kind,semantic_committed)
         SELECT $1, format('bulk-%06s', n), $2, 'task_get', sha256('d'::bytea), 'd', 'succeeded',
                jsonb_build_object('other', format('unrelated-%s', n)), 'command', true
         FROM generate_series(1, $3) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(PROJECT)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

async fn ticket_purged(pool: &PgPool, id: &str) -> bool {
    sqlx::query_scalar("SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[path = "lookahead.rs"]
mod lookahead;

/// Trickle-purge 24 h lookahead: ticket 1 due now, ticket 2 due in 2 hours.
/// Turn 1 scans once (covering both); once ticket 2 becomes due, Turn 2 reuses
/// the cached scan via `catch_up` with ZERO full `page_head` scans!
pub(crate) async fn trickle_purge_24h_lookahead_reuses_one_scan() {
    let f = init_purge_fixture().await;
    seed_trickle_fixture(&f.pool).await;

    f.store.retention_scan_turn().await.unwrap();
    assert!(ticket_purged(&f.pool, "t-trickle-1").await);
    assert!(!ticket_purged(&f.pool, "t-trickle-2").await);

    age_trickle_ticket(&f.pool, "t-trickle-2").await;
    let (turn, waits) =
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn.unwrap();
    assert_trickle_reused(&f.pool, &waits).await;
}

async fn seed_trickle_fixture(pool: &PgPool) {
    seed_bulk_commands(pool, 1_200).await;
    seed_ticket_at(
        pool,
        PROJECT,
        "t-trickle-1",
        "CL-8811",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_ticket_at(pool, PROJECT, "t-trickle-2", "CL-8812", "st-done", 70).await;
    insert_command(
        pool,
        CommandSeed {
            id: "zzz-trickle-2-cmd",
            project: Some(PROJECT),
            method: "task_get",
            receipt_kind: "command",
            state: "succeeded",
            result: Some(json!({"task_id": "t-trickle-2"})),
            payload: None,
            protected: false,
            digest: "d-tr2",
        },
    )
    .await;
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn age_trickle_ticket(pool: &PgPool, tid: &str) {
    sqlx::query(
        "UPDATE checklist.tickets
         SET updated_at=updated_at-interval '4 hours',
             closed_at=closed_at-interval '4 hours',
             close_activity_at=close_activity_at-interval '4 hours'
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(tid)
    .execute(pool)
    .await
    .unwrap();
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn assert_trickle_reused(pool: &PgPool, waits: &[super::table_gate::TableWait]) {
    let pages = waits
        .iter()
        .filter(|w| w.query.contains(PAGE_SCAN_MARK))
        .count();
    let catchups: Vec<_> = waits
        .iter()
        .filter(|w| w.query.contains(CATCHUP_MARK))
        .collect();
    let cmd_state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.commands WHERE command_id='zzz-trickle-2-cmd'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        (
            ticket_purged(pool, "t-trickle-2").await,
            pages,
            catchups.len(),
            catchups.first().is_some_and(|w| w.fence_free),
            cmd_state.as_str(),
        ),
        (true, 0, 1, true, "expired")
    );
}

/// Mid-scan `57014`: page 1 finishes (1,000 rows) and queues a detached payload;
/// `bodies.sql` is canceled with `57014`. Next turn resumes from page 1's cursor
/// without re-reading page 1 and expires both page-1 and page-2 receipts.
pub(crate) async fn mid_scan_57014_preserves_progress_and_resumes() {
    let f = init_purge_fixture().await;
    seed_resume_fixture(&f.pool).await;

    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.payload_parts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let (turn1, ()) = tokio::join!(
        f.store.retention_scan_turn(),
        cancel_waiting_query(&f.pool, blocker, "%retention_receipt_payload%"),
    );
    let err = turn1.expect_err("canceled bodies.sql must surface STORE_UNAVAILABLE");
    assert_eq!(
        (
            err.code(),
            err.sqlstate(),
            ticket_purged(&f.pool, "t-resume").await,
            read_sweep(&f.pool).await["ticket"].is_null(),
        ),
        ("STORE_UNAVAILABLE", Some("57014"), false, true)
    );

    let (turn2, waits) =
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn2.unwrap();
    assert_resumed_without_reread(&f.pool, &waits).await;
}

async fn seed_resume_fixture(pool: &PgPool) {
    seed_bulk_commands(pool, 1_200).await;
    seed_ticket_at(pool, PROJECT, "t-resume", "CL-8813", "st-done", AGED_HOURS).await;
    let payload_id = insert_payload(pool, br#"{"task_id":"t-resume"}"#).await;
    insert_command(
        pool,
        CommandSeed {
            id: "aaa-page1-body",
            project: Some(PROJECT),
            method: "task_get",
            receipt_kind: "command",
            state: "succeeded",
            result: None,
            payload: Some(payload_id),
            protected: false,
            digest: "d-p1",
        },
    )
    .await;
    insert_command(
        pool,
        CommandSeed {
            id: "zzz-page2-inline",
            project: Some(PROJECT),
            method: "task_get",
            receipt_kind: "command",
            state: "succeeded",
            result: Some(json!({"task_id": "t-resume"})),
            payload: None,
            protected: false,
            digest: "d-p2",
        },
    )
    .await;
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn assert_resumed_without_reread(pool: &PgPool, waits: &[super::table_gate::TableWait]) {
    let pages: Vec<_> = waits
        .iter()
        .filter(|w| w.query.contains(PAGE_SCAN_MARK))
        .collect();
    let expired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.commands
         WHERE command_id IN ('aaa-page1-body','zzz-page2-inline') AND state='expired'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        (
            pages.len(),
            pages.first().is_some_and(|w| w.fence_free),
            ticket_purged(pool, "t-resume").await,
            expired,
        ),
        (1, true, true, 2)
    );
}

/// Persistent `57014` shrinks `page_limit` down to `MIN_PAGE_LIMIT` (`10`), then
/// passes the stuck ticket after bounded retries so sibling tickets purge cleanly.
pub(crate) async fn persistent_57014_passes_stuck_ticket() {
    let f = init_purge_fixture().await;
    seed_bulk_commands(&f.pool, 40).await;
    seed_ticket_at(
        &f.pool,
        PROJECT,
        "t-stuck-a",
        "CL-8814",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_ticket_at(
        &f.pool,
        PROJECT,
        "t-stuck-b",
        "CL-8815",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_sweep_at_project(&f.pool, PROJECT).await;

    for attempt in 1..=6 {
        cancel_page_turn(&f, attempt).await;
    }
    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, "t-stuck-a").await,
            ticket_purged(&f.pool, "t-stuck-b").await,
        ),
        (false, true)
    );
}

async fn cancel_page_turn(f: &super::identity_fixture::Fixture, attempt: usize) {
    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.commands IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let (res, ()) = tokio::join!(
        f.store.retention_scan_turn(),
        cancel_waiting_query(&f.pool, blocker, "%One bounded primary-key page%"),
    );
    let err = res.expect_err("canceled page scan must fail with 57014");
    let expected_cursor = (attempt == 6).then_some(json!("t-stuck-a"));
    assert_eq!(
        (err.sqlstate(), read_sweep(&f.pool).await["ticket"].clone()),
        (
            Some("57014"),
            expected_cursor.unwrap_or(serde_json::Value::Null)
        )
    );
}

/// Lock timeout (`55P03`) after finished scan reuses the scan via `catch_up`
/// (0 full rescans), holds cursor twice, and passes on the 3rd consecutive lock timeout.
pub(crate) async fn lock_timeout_55p03_reuses_scan_and_passes() {
    let f = init_purge_fixture().await;
    seed_lock_fixture(&f.pool).await;
    let mut fence = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *fence)
        .await
        .unwrap();

    let err1 = f.store.retention_scan_turn().await.unwrap_err();
    assert_eq!(
        (
            err1.sqlstate(),
            read_sweep(&f.pool).await["ticket"].is_null()
        ),
        (Some("55P03"), true)
    );
    assert_lock_retry_reused(&f, serde_json::Value::Null).await;
    assert_lock_retry_reused(&f, json!("t-lock-1")).await;
    fence.rollback().await.unwrap();

    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, "t-lock-1").await,
            ticket_purged(&f.pool, "t-lock-2").await,
        ),
        (false, true)
    );
}

async fn seed_lock_fixture(pool: &PgPool) {
    seed_bulk_commands(pool, 40).await;
    seed_ticket_at(pool, PROJECT, "t-lock-1", "CL-8816", "st-done", AGED_HOURS).await;
    seed_ticket_at(pool, PROJECT, "t-lock-2", "CL-8817", "st-done", AGED_HOURS).await;
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn assert_lock_retry_reused(
    f: &super::identity_fixture::Fixture,
    expected_cursor: serde_json::Value,
) {
    let (res, waits) =
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()).await;
    let page_scans = waits
        .iter()
        .filter(|w| w.query.contains(PAGE_SCAN_MARK))
        .count();
    assert_eq!(
        (
            res.unwrap_err().sqlstate(),
            page_scans,
            read_sweep(&f.pool).await["ticket"].clone(),
        ),
        (Some("55P03"), 0, expected_cursor)
    );
}

/// `CLAIM_CONFLICT`-blocked due purge tickets scan ZERO `commands` rows while
/// still recording their exact `keep` cleanup pass.
pub(crate) async fn claim_conflict_blocked_tickets_scan_zero_commands() {
    let f = init_purge_fixture().await;
    seed_claim_conflict_fixture(&f.pool).await;

    let (turn, waits) =
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn.unwrap();
    assert!(
        waits.is_empty(),
        "blocked tickets must scan 0 commands rows"
    );
    for tid in ["t-blk-deliv", "t-blk-review"] {
        assert_keep_reason(&f.pool, tid, "CLAIM_CONFLICT").await;
    }
}

async fn seed_claim_conflict_fixture(pool: &PgPool) {
    seed_bulk_commands(pool, 200).await;
    seed_ticket_at(
        pool,
        PROJECT,
        "t-blk-deliv",
        "CL-8818",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_ticket_at(
        pool,
        PROJECT,
        "t-blk-review",
        "CL-8819",
        "st-done",
        AGED_HOURS,
    )
    .await;
    seed_note(
        pool,
        PROJECT,
        "n-blk-deliv",
        "t-blk-deliv",
        "msg",
        AGED_HOURS,
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,external_outcome,created_at)
         VALUES ($1,'del-unknown-888',1,'n-blk-deliv','sess-888',1,'queued','unknown',
                 clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES ($1,'man-blk-888',1,'t-blk-review',sha256('m'::bytea),1,clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES ($1,'rr-blk-888',1,'t-blk-review','man-blk-888','review','queued',
                 clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn assert_keep_reason(pool: &PgPool, tid: &str, expected: &str) {
    let pass: (String, String) = sqlx::query_as(
        "SELECT i.descriptor->>'action', i.descriptor->>'reason'
         FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.task_id=$2 AND j.kind='ticket_cleanup_pass'
         ORDER BY j.storage_order DESC LIMIT 1",
    )
    .bind(PROJECT)
    .bind(tid)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(pass, ("keep".into(), expected.into()));
}
