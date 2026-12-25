//! CL-782 / CL-803: operator gates around the L3 reader switch and the Phase C retirement
//! migration (070258). Tests a populated 070257 store through every 070257 NULL/soak/validation/
//! backup gate refusal, proves 070258 refuses (55000) without a receipt or when the retirement
//! check fails, and proves 070258-070261 succeed with a valid receipt and passing check.
use crate::cutover::OBJECTS;
use crate::fixture::{ARBITRARY, SEED};
use crate::oracle::{count, exec, open_at};
use sqlx::PgPool;

const SET_L3: &str = "SELECT checklist.epic_ref_set_readers('l3')";
const RETIRE: &str = "SELECT checklist.epic_ref_retire_l0()";
const BACKUP: &str = "INSERT INTO checklist.backup_generations (id, revision, state, created_at,
    completed_at, manifest_object, manifest_sha256, cleanup_proof_order, verified_at)
    VALUES ('bk-2', 1, 'complete', now(), now(), 'c1782000-0000-4000-8000-000000000999',
            sha256('manifest'), 2, now())";
const MIG_070258: &str =
    include_str!("../../../checklist-store-core/migrations/070258_retire_epic_incoming_refs.sql");

/// The refusal's SQLSTATE and message.
pub(crate) async fn refusal(pool: &PgPool, sql: &str) -> (String, String) {
    let err = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .expect_err(sql);
    let db = err.as_database_error().expect("database refusal");
    (
        db.code().unwrap_or_default().into_owned(),
        db.message().to_owned(),
    )
}

pub(crate) async fn assert_refused(pool: &PgPool, sql: &str, code: &str, reason: &str) {
    let (got, message) = refusal(pool, sql).await;
    assert!(
        got == code && message.contains(reason),
        "{sql}: {got} {message}"
    );
}

async fn run_070257_validate(pool: &PgPool) -> (i64, bool) {
    exec(
        pool,
        "CALL checklist.epic_ref_validate_run(batch => 50, pause_ratio => 0)",
    )
    .await;
    let diffs = count(
        pool,
        "SELECT differences FROM checklist.epic_ref_validation_runs ORDER BY id DESC LIMIT 1",
    )
    .await;
    let validated = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_layout l
         JOIN checklist.epic_ref_validation_runs r ON r.id = l.validated_run
         WHERE r.id = (SELECT max(id) FROM checklist.epic_ref_validation_runs)",
    )
    .await;
    (diffs, validated == 1)
}

async fn try_apply_070258_refused(pool: &PgPool, reason: &str) {
    let mut tx = pool.begin().await.expect("070258 refusal tx");
    let err = sqlx::raw_sql(MIG_070258)
        .execute(&mut *tx)
        .await
        .expect_err("070258 must refuse");
    let db = err.as_database_error().expect("database refusal");
    assert_eq!(db.code().as_deref(), Some("55000"), "{err}");
    assert!(db.message().contains(reason), "{err}");
    tx.rollback().await.unwrap();
    let still_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('checklist.epic_incoming_refs') IS NOT NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(still_exists, "refused 070258 must keep epic_incoming_refs");
}

/// NULL arguments and NULL readers_since never bypass the reader or retirement gates.
async fn null_gate_guards(pool: &PgPool) {
    for sql in [
        "SELECT checklist.epic_ref_l0_retirement_check(NULL)",
        "SELECT checklist.epic_ref_retire_l0(NULL)",
    ] {
        assert_refused(pool, sql, "55000", "at least one day").await;
    }
    assert_eq!(
        count(
            pool,
            "SELECT count(*) FROM checklist.epic_ref_retirement_receipts"
        )
        .await,
        0,
        "NULL soak must record no retirement receipt"
    );
    assert_refused(
        pool,
        "UPDATE checklist.epic_ref_layout SET readers_since = NULL",
        "23514",
        "epic_ref_layout_readers_since_check",
    )
    .await;
    let mut tx = pool.begin().await.expect("null readers_since tx");
    sqlx::raw_sql(
        "ALTER TABLE checklist.epic_ref_layout DROP CONSTRAINT epic_ref_layout_readers_since_check;
         UPDATE checklist.epic_ref_layout SET readers_since = NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("simulate null readers_since");
    let err = sqlx::raw_sql("SELECT checklist.epic_ref_l0_retirement_check(interval '7 days')")
        .execute(&mut *tx)
        .await
        .expect_err("null readers_since must refuse retirement");
    let db = err.as_database_error().expect("database refusal");
    assert_eq!(db.code().as_deref(), Some("55000"));
    assert!(
        db.message().contains("less than the soak"),
        "{}",
        db.message()
    );
    tx.rollback().await.unwrap();
}

async fn l3_edge_count(pool: &PgPool) -> i64 {
    count(
        pool,
        "SELECT (SELECT count(*) FROM checklist.epic_ref_edges)
              + (SELECT count(*) FROM checklist.epic_ref_sources s
                 JOIN checklist.epic_ref_shape_keys k ON k.shape = s.shape)",
    )
    .await
}

/// On a populated 070257 store, prove 070258 refuses without a receipt, with malformed receipts,
/// or when epic_ref_l0_retirement_check fails.
async fn verify_070258_refusals(pool: &PgPool) {
    try_apply_070258_refused(pool, "no epic_ref_retirement_receipts receipt").await;
    for bad_evidence in [
        "'{\"soak\": null}'::jsonb",
        "'{\"soak\": \"not-an-interval\"}'::jsonb",
    ] {
        exec(
            pool,
            &format!("INSERT INTO checklist.epic_ref_retirement_receipts (evidence) VALUES ({bad_evidence})"),
        )
        .await;
        try_apply_070258_refused(pool, "malformed soak").await;
        exec(pool, "DELETE FROM checklist.epic_ref_retirement_receipts").await;
    }
    exec(pool, BACKUP).await;
    assert!(count(pool, RETIRE).await >= 1);
    exec(pool, "SELECT checklist.epic_ref_set_readers('l0')").await;
    try_apply_070258_refused(pool, "readers do not use L3").await;
}

/// Restore passing preconditions and prove 070258..070261 drop L0 cleanly and preserve L3 edges.
async fn verify_070258_migration_gate(pool: &PgPool) {
    verify_070258_refusals(pool).await;
    exec(pool, SET_L3).await;
    exec(
        pool,
        "UPDATE checklist.epic_ref_layout SET readers_since = now() - interval '8 days'",
    )
    .await;
    assert_eq!(run_070257_validate(pool).await, (0, true));
    exec(
        pool,
        "UPDATE checklist.backup_generations SET completed_at = now() + interval '1 second' WHERE id = 'bk-2'",
    )
    .await;
    let l3_edges_before = l3_edge_count(pool).await;

    checklist_store_core::migrate(pool, checklist_store_migrations::migrator())
        .await
        .expect("migrate 070257 store through 070261 with valid receipt");
    let l0_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('checklist.epic_incoming_refs') IS NOT NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!l0_exists, "070258 must drop checklist.epic_incoming_refs");
    let reads_l3: bool = sqlx::query_scalar("SELECT checklist.epic_ref_reads_l3()")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(reads_l3, "retired store must read L3");
    assert_eq!(
        l3_edges_before,
        l3_edge_count(pool).await,
        "L3 edges preserved across drop"
    );
}

async fn verify_phase_b_reader_gates(pool: &PgPool) {
    for sql in [
        "SELECT checklist.epic_ref_set_readers('l4')",
        "SELECT checklist.epic_ref_set_readers(NULL)",
    ] {
        assert_refused(pool, sql, "22023", "l0 or l3").await;
    }
    assert_refused(pool, SET_L3, "55000", "completed backfill").await;
    exec(pool, "SELECT checklist.epic_ref_l3_rebuild()").await;
    exec(
        pool,
        "CALL checklist.epic_ref_backfill_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)",
    )
    .await;
    assert_refused(pool, SET_L3, "55000", "passing latest validation").await;
    assert_eq!(run_070257_validate(pool).await, (0, true));
}

async fn verify_phase_c_receipt_gates(pool: &PgPool) {
    assert_refused(pool, RETIRE, "55000", "readers do not use L3").await;
    exec(pool, SET_L3).await;
    assert_refused(pool, RETIRE, "55000", "less than the soak").await;
    assert_refused(
        pool,
        "SELECT checklist.epic_ref_retire_l0(interval '1 hour')",
        "55000",
        "at least one day",
    )
    .await;
    null_gate_guards(pool).await;
    exec(
        pool,
        "UPDATE checklist.epic_ref_layout SET readers_since = now() - interval '8 days'",
    )
    .await;
    exec(
        pool,
        "UPDATE checklist.epic_ref_validation_runs SET started_at = now() - interval '9 days'",
    )
    .await;
    assert_refused(pool, RETIRE, "55000", "started after readers moved").await;
    assert_eq!(run_070257_validate(pool).await, (0, true));
    assert_refused(pool, RETIRE, "55000", "no verified backup generation").await;
}

/// Full Phase B & C gate test starting from a populated 070257 store.
pub(crate) async fn reader_and_retirement_gates() {
    let pool = open_at(70257).await;
    for sql in [SEED, ARBITRARY, OBJECTS] {
        exec(&pool, sql).await;
    }
    verify_phase_b_reader_gates(&pool).await;
    verify_phase_c_receipt_gates(&pool).await;
    verify_070258_migration_gate(&pool).await;
}
