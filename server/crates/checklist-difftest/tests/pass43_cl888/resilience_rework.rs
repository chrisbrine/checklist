//! Pass 43 rework regression tests for CL-888 review findings f-1, f-2, f-3.

use super::fixture::{
    AGED_HOURS, CommandSeed, cancel_waiting_query, init_purge_fixture, insert_command, read_sweep,
    seed_note, seed_sweep_at_project, seed_ticket_at,
};
use super::identity_fixture::{Fixture, OWNER_PRINCIPAL, PROJECT};
use super::table_gate::table_waits;
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records::save_closed_policy;
use serde_json::{Value, json};
use sqlx::PgPool;

const PAGE_SCAN_MARK: &str = "One bounded primary-key page";

async fn ticket_purged(pool: &PgPool, id: &str) -> bool {
    sqlx::query_scalar("SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// f-1: A `57014` timeout inside `narrow_shared_overflow` must settle and pass
/// the overflowing ticket, keep the shared wave scan, finish the sibling in the
/// same turn, and persist `save_sweep`.
pub(crate) async fn narrow_overflow_timeout_settles_ticket_and_preserves_wave_scan() {
    let f = init_purge_fixture().await;
    seed_overflow_wave(&f.pool).await;

    let err = run_canceled_table_lock(
        &f,
        "LOCK TABLE checklist.triage_memberships IN ACCESS EXCLUSIVE MODE",
        "%triage_memberships%",
    )
    .await;
    assert_eq!(
        (
            err.code(),
            err.sqlstate(),
            ticket_purged(&f.pool, "t-ovf-a").await,
            ticket_purged(&f.pool, "t-ovf-b").await,
            read_sweep(&f.pool).await["ticket"].clone(),
        ),
        (
            "STORE_UNAVAILABLE",
            Some("57014"),
            false,
            true,
            json!("t-ovf-b"),
        )
    );
}

async fn seed_overflow_wave(pool: &PgPool) {
    seed_ticket_at(pool, PROJECT, "t-ovf-a", "CL-8821", "st-done", AGED_HOURS).await;
    seed_ticket_at(pool, PROJECT, "t-ovf-b", "CL-8822", "st-done", AGED_HOURS).await;
    seed_note(
        pool,
        PROJECT,
        "n-ovf-shared",
        "t-ovf-a",
        "shared",
        AGED_HOURS,
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,receipt_kind,semantic_committed)
         SELECT $1, format('ovf-%05s', n), $2, 'task_get', sha256('o'::bytea), 'o', 'succeeded',
                jsonb_build_object('note', 'n-ovf-shared', 'i', n), 'command', true
         FROM generate_series(1, 20002) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    seed_sweep_at_project(pool, PROJECT).await;
}

/// f-2: Leading `done_evidence` and `CLAIM_CONFLICT`-blocked tickets ahead of
/// `batch.ready[0]` must execute and settle BEFORE `prepare_scan` so persistent
/// `57014` on `batch.ready[0]` cannot jump `next.ticket` past them and starve them.
pub(crate) async fn leading_blocked_and_done_evidence_tickets_are_not_starved() {
    let f = init_purge_fixture().await;
    seed_prefix_starvation_fixture(&f.pool).await;

    for attempt in 1..=6 {
        cancel_commands_page(&f, attempt, "t-f2-2-ready").await;
    }
    assert_prefix_settled_before_ready(&f.pool).await;
    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, "t-f2-2-ready").await,
            ticket_purged(&f.pool, "t-f2-3-ok").await,
        ),
        (false, true)
    );
}

async fn seed_prefix_starvation_fixture(pool: &PgPool) {
    enable_done_evidence_policy(pool).await;
    seed_ticket_at(pool, PROJECT, "t-f2-0-ev", "CL-8823", "st-done", 1).await;
    seed_blocked_ticket(pool, "t-f2-1-blk", "CL-8824", "n-f2-blk", "del-f2-unk").await;
    seed_two_ready_tickets(pool, "t-f2-2-ready", "t-f2-3-ok").await;
}

async fn seed_blocked_ticket(pool: &PgPool, id: &str, key: &str, note_id: &str, deliv_id: &str) {
    seed_ticket_at(pool, PROJECT, id, key, "st-done", AGED_HOURS).await;
    seed_note(pool, PROJECT, note_id, id, "m", AGED_HOURS).await;
    sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,state,external_outcome,created_at)
         VALUES ($1,$2,1,$3,'sess-f2',1,'queued','unknown',
                 clock_timestamp()-interval '240 hours')",
    )
    .bind(PROJECT)
    .bind(deliv_id)
    .bind(note_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn enable_done_evidence_policy(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    save_closed_policy(
        &mut tx,
        PROJECT,
        ClosedPolicy {
            closed_days: 3,
            closed_purge_enabled: true,
            done_evidence_enabled: true,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn cancel_commands_page(f: &Fixture, attempt: usize, ready_id: &str) {
    let err = run_canceled_table_lock(
        f,
        "LOCK TABLE checklist.commands IN ACCESS EXCLUSIVE MODE",
        "%One bounded primary-key page%",
    )
    .await;
    let cursor = read_sweep(&f.pool).await["ticket"].clone();
    let expected = if attempt < 6 { "t-f2-1-blk" } else { ready_id };
    assert_eq!((err.sqlstate(), cursor), (Some("57014"), json!(expected)));
}

async fn run_canceled_table_lock(
    f: &Fixture,
    lock_sql: &'static str,
    pattern: &str,
) -> checklist_store_core::Error {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(lock_sql).execute(&mut *tx).await.unwrap();
    let (res, ()) = tokio::join!(
        f.store.retention_scan_turn(),
        cancel_waiting_query(&f.pool, tx, pattern),
    );
    res.expect_err("canceled scan turn must fail with 57014")
}

async fn assert_prefix_settled_before_ready(pool: &PgPool) {
    let ev_done: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.storage_jobs
          WHERE project_id=$1 AND task_id='t-f2-0-ev'
            AND kind='ticket_object_delete' AND cause='done_evidence')",
    )
    .bind(PROJECT)
    .fetch_one(pool)
    .await
    .unwrap();
    let blk_reason: Option<String> = sqlx::query_scalar(
        "SELECT i.descriptor->>'reason'
         FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.task_id='t-f2-1-blk' AND j.kind='ticket_cleanup_pass'
         ORDER BY j.storage_order DESC LIMIT 1",
    )
    .bind(PROJECT)
    .fetch_optional(pool)
    .await
    .unwrap();
    assert_eq!(
        (ev_done, blk_reason.as_deref()),
        (true, Some("CLAIM_CONFLICT"))
    );
}

/// f-3(a): Persistent `55P03` lock timeout inside `step_unit` must count against
/// `lock_streak`, hold cursor twice, and pass the stuck ticket on the 3rd turn.
pub(crate) async fn step_unit_lock_timeout_55p03_passes_after_bounded_retries() {
    let f = init_purge_fixture().await;
    seed_two_ready_tickets(&f.pool, "t-f3a-1", "t-f3a-2").await;

    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.commands IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    assert_three_lock_turns(&f, "t-f3a-1").await;
    blocker.rollback().await.unwrap();

    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, "t-f3a-1").await,
            ticket_purged(&f.pool, "t-f3a-2").await,
        ),
        (false, true)
    );
}

/// f-3(b): `57014` and `55P03` inside `prescan_shared_previews` (`build_scan`,
/// querying `epic_unproven_sources`) AND inside `precheck_purge_batch`
/// (`cleanup_previews`) must settle `first`, persist `save_sweep`, and advance
/// past the stuck ticket.
pub(crate) async fn prescan_shared_previews_errors_settle_and_advance() {
    verify_57014_passes_ticket(
        "LOCK TABLE checklist.epic_unproven_sources IN ACCESS EXCLUSIVE MODE",
        "%epic_unproven_sources%",
        "t-f3b-1",
        "t-f3b-2",
    )
    .await;
    verify_57014_passes_ticket(
        "LOCK TABLE checklist.cleanup_previews IN ACCESS EXCLUSIVE MODE",
        "%cleanup_previews%",
        "t-f3b-p1",
        "t-f3b-p2",
    )
    .await;
    verify_previews_55p03_passes_after_three_turns().await;
}

async fn verify_57014_passes_ticket(
    lock_sql: &'static str,
    pattern: &str,
    first: &str,
    second: &str,
) {
    let f = init_purge_fixture().await;
    seed_two_ready_tickets(&f.pool, first, second).await;

    let err = run_canceled_table_lock(&f, lock_sql, pattern).await;
    assert_eq!(
        (err.sqlstate(), read_sweep(&f.pool).await["ticket"].clone()),
        (Some("57014"), json!(first))
    );

    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, first).await,
            ticket_purged(&f.pool, second).await,
        ),
        (false, true)
    );
}

async fn verify_previews_55p03_passes_after_three_turns() {
    let f = init_purge_fixture().await;
    seed_two_ready_tickets(&f.pool, "t-f3b-l1", "t-f3b-l2").await;

    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.epic_unproven_sources IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    assert_three_lock_turns(&f, "t-f3b-l1").await;
    blocker.rollback().await.unwrap();

    f.store.retention_scan_turn().await.unwrap();
    assert_eq!(
        (
            ticket_purged(&f.pool, "t-f3b-l1").await,
            ticket_purged(&f.pool, "t-f3b-l2").await,
        ),
        (false, true)
    );
}

async fn seed_two_ready_tickets(pool: &PgPool, t1: &str, t2: &str) {
    seed_ticket_at(pool, PROJECT, t1, "CL-8831", "st-done", AGED_HOURS).await;
    seed_ticket_at(pool, PROJECT, t2, "CL-8832", "st-done", AGED_HOURS).await;
    insert_command(
        pool,
        CommandSeed {
            id: "cmd-f3-seed",
            project: Some(PROJECT),
            method: "task_get",
            receipt_kind: "command",
            state: "succeeded",
            result: Some(json!({"unrelated": true})),
            payload: None,
            protected: false,
            digest: "d-f3",
        },
    )
    .await;
    seed_sweep_at_project(pool, PROJECT).await;
}

async fn assert_three_lock_turns(f: &Fixture, first_id: &str) {
    for attempt in 1..=3 {
        let err = f.store.retention_scan_turn().await.unwrap_err();
        let want = if attempt < 3 {
            Value::Null
        } else {
            json!(first_id)
        };
        assert_eq!(
            (err.sqlstate(), read_sweep(&f.pool).await["ticket"].clone()),
            (Some("55P03"), want)
        );
    }
}

/// f-4: When `precheck_purge_batch` returns a partial blocked-only batch
/// (`blocked = {t-f4-0-blk}`, `ready = []`) after `t-f4-1-p2` fails precheck,
/// `run_no_scan` must keep `t-f4-0-blk` with 0 `commands` reads and break
/// before `t-f4-1-p2` (`tickets_complete = false`) instead of falling through
/// into unshared `closed_turn`/`scan_single` for `t-f4-1-p2` and `t-f4-2-p3`.
#[checklist_test_pg::pg_test]
async fn partial_blocked_batch_does_not_fall_through_to_unshared_scan() {
    let f = init_purge_fixture().await;
    seed_blocked_ticket(&f.pool, "t-f4-0-blk", "CL-8840", "n-f4-blk", "del-f4-unk").await;
    seed_two_ready_tickets(&f.pool, "t-f4-1-p2", "t-f4-2-p3").await;

    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.cleanup_previews IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let ((turn1, waits1), ()) = tokio::join!(
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()),
        cancel_waiting_query(&f.pool, blocker, "%cleanup_previews%"),
    );
    turn1.unwrap();
    let kept_conflict: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT FROM checklist.storage_jobs j
            JOIN checklist.storage_job_items i ON i.job_id=j.id
            WHERE j.project_id=$1 AND j.task_id='t-f4-0-blk'
              AND j.kind='ticket_cleanup_pass'
              AND i.descriptor->>'action'='keep'
              AND i.descriptor->>'reason'='CLAIM_CONFLICT')",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let sweep1 = read_sweep(&f.pool).await;
    assert_eq!(
        (
            waits1.len(),
            kept_conflict,
            sweep1["ticket"].clone(),
            sweep1["tickets_complete"].clone(),
            ticket_purged(&f.pool, "t-f4-1-p2").await,
            ticket_purged(&f.pool, "t-f4-2-p3").await,
        ),
        (0, true, json!("t-f4-0-blk"), json!(false), false, false)
    );
    assert_f4_second_turn_shared_scan(&f).await;
}

async fn assert_f4_second_turn_shared_scan(f: &Fixture) {
    let (turn2, waits2) =
        table_waits(&f.pool, "checklist.commands", f.store.retention_scan_turn()).await;
    turn2.unwrap();
    let page_scans = waits2
        .iter()
        .filter(|w| w.query.contains(PAGE_SCAN_MARK))
        .count();
    let sweep2 = read_sweep(&f.pool).await;
    assert_eq!(
        (
            page_scans,
            sweep2["ticket"].clone(),
            sweep2["tickets_complete"].clone(),
            ticket_purged(&f.pool, "t-f4-1-p2").await,
            ticket_purged(&f.pool, "t-f4-2-p3").await,
        ),
        (1, json!("t-f4-2-p3"), json!(true), true, true)
    );
}
