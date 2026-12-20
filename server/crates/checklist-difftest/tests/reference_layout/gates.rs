//! CL-782: the operator gates around the L3 layout and the CL-769 review fixes (070254).
//! Readers move to L3 only after a completed backfill and a passing latest validation;
//! L0 retirement (phase C) is recorded only with readers on L3 for the soak, a passing
//! validation started after the move and a verified backup generation completed after it.
use crate::cutover::seeded;
use crate::live::{L0_FINGERPRINT, import_proof, rebuild_and_validate, validate};
use crate::oracle::{LIVE, assert_live_matches, count, edge_diff, exec};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;

/// The refusal's SQLSTATE and message.
async fn refusal(pool: &PgPool, sql: &str) -> (String, String) {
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

async fn assert_refused(pool: &PgPool, sql: &str, code: &str, reason: &str) {
    let (got, message) = refusal(pool, sql).await;
    assert!(
        got == code && message.contains(reason),
        "{sql}: {got} {message}"
    );
}

const SET_L3: &str = "SELECT checklist.epic_ref_set_readers('l3')";
const RETIRE: &str = "SELECT checklist.epic_ref_retire_l0()";
const BACKUP: &str = "INSERT INTO checklist.backup_generations (id, revision, state, created_at,
    completed_at, manifest_object, manifest_sha256, cleanup_proof_order, verified_at)
    VALUES ('bk-2', 1, 'complete', now(), now(), 'c1782000-0000-4000-8000-000000000999',
            sha256('manifest'), 2, now())";

/// The reader switch refuses an unknown layout and, for L3, a missing backfill or a
/// backfill without a passing validation.
async fn reader_switch(pool: &PgPool) {
    assert_refused(
        pool,
        "SELECT checklist.epic_ref_set_readers('l4')",
        "22023",
        "l0 or l3",
    )
    .await;
    assert_refused(
        pool,
        "SELECT checklist.epic_ref_set_readers(NULL)",
        "22023",
        "l0 or l3",
    )
    .await;
    assert_refused(pool, SET_L3, "55000", "completed backfill").await;
    exec(pool, "SELECT checklist.epic_ref_l3_rebuild()").await;
    exec(pool, "CALL checklist.epic_ref_backfill_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)").await;
    assert_refused(pool, SET_L3, "55000", "passing latest validation").await;
    assert_eq!(validate(pool).await, (0, true));
}

/// The receipt of the passing gate and the run it names; then a failing validation, which
/// sends readers back to L0, closes the gate again.
async fn retirement_receipt(pool: &PgPool) {
    exec(pool, BACKUP).await;
    let receipt = count(pool, RETIRE).await;
    let recorded = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_retirement_receipts",
    )
    .await;
    let evidence = count(
        pool,
        &format!(
            "SELECT (evidence->>'validated_run')::bigint
        FROM checklist.epic_ref_retirement_receipts WHERE id = {receipt}"
        ),
    )
    .await;
    let latest = count(
        pool,
        "SELECT max(id) FROM checklist.epic_ref_validation_runs",
    )
    .await;
    assert_eq!(
        (recorded, evidence),
        (1, latest),
        "one receipt, naming the passing run"
    );
    exec(pool, "DELETE FROM checklist.epic_ref_edges WHERE source = (SELECT max(source) FROM checklist.epic_ref_edges)").await;
    assert!(
        validate(pool).await.0 >= 1,
        "the lost edge fails validation"
    );
    assert_refused(pool, RETIRE, "55000", "readers do not use L3").await;
}

/// NULL arguments and NULL readers_since never bypass the reader or retirement gates.
async fn null_gate_guards(pool: &PgPool) {
    for sql in [
        "SELECT checklist.epic_ref_l0_retirement_check(NULL)",
        "SELECT checklist.epic_ref_retire_l0(NULL)",
    ] {
        assert_refused(pool, sql, "55000", "at least one day").await;
    }
    let receipts = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_retirement_receipts",
    )
    .await;
    assert_eq!(receipts, 0, "NULL soak must record no retirement receipt");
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
    tx.rollback().await.expect("rollback null readers_since tx");
}

/// The reader switch refuses without a completed, validated backfill; phase C refuses
/// until every piece of recorded parity is there, then records a receipt with it.
pub(crate) async fn reader_and_retirement_gates() {
    let pool = seeded().await;
    reader_switch(&pool).await;
    assert_refused(&pool, RETIRE, "55000", "readers do not use L3").await;
    exec(&pool, SET_L3).await;
    assert_refused(&pool, RETIRE, "55000", "less than the soak").await;
    assert_refused(
        &pool,
        "SELECT checklist.epic_ref_retire_l0(interval '1 hour')",
        "55000",
        "at least one day",
    )
    .await;
    null_gate_guards(&pool).await;
    exec(
        &pool,
        "UPDATE checklist.epic_ref_layout SET readers_since = now() - interval '8 days'",
    )
    .await;
    exec(
        &pool,
        "UPDATE checklist.epic_ref_validation_runs SET started_at = now() - interval '9 days'",
    )
    .await;
    assert_refused(&pool, RETIRE, "55000", "started after readers moved").await;
    assert_eq!(
        validate(&pool).await,
        (0, true),
        "readers stay on L3 through a passing run"
    );
    assert_refused(&pool, RETIRE, "55000", "no verified backup generation").await;
    retirement_receipt(&pool).await;
}

/// Advice 1: a rebuild while a backfill run sleeps between batches stops that run, which
/// must not stamp the emptied L3 complete; a new run completes it.
async fn rebuild_during_backfill(pool: &PgPool) {
    exec(pool, "SELECT checklist.epic_ref_l3_rebuild()").await;
    let options = pool.connect_options();
    let mut runner = PgConnection::connect_with(&options)
        .await
        .expect("second session");
    let run = tokio::spawn(async move {
        sqlx::raw_sql("CALL checklist.epic_ref_backfill_run(batch => 1, pause_ratio => 2000, max_wal_mb_per_s => 1000)")
            .execute(&mut runner)
            .await
            .map(|_| ())
    });
    let read = "SELECT coalesce(sum(rows_read), 0)::bigint FROM checklist.epic_ref_backfill";
    while count(pool, read).await == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    exec(
        pool,
        "SET lock_timeout = '5s'; SELECT checklist.epic_ref_l3_rebuild(); RESET lock_timeout",
    )
    .await;
    run.await
        .expect("backfill task")
        .expect("the stopped run returns normally");
    let stamped = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_layout
        WHERE backfill_completed_at IS NOT NULL OR backfill_started_at IS NOT NULL",
    )
    .await;
    assert_eq!(stamped, 0, "a rebuilt L3 must not be stamped complete");
    assert!(
        edge_diff(pool, LIVE).await > 100,
        "L3 stays empty after the stopped run"
    );
}

/// Advice 2: an importer-only source reindexed with a document that names nothing leaves
/// no L3 source row behind (validation would report it missing from L0).
async fn keyless_reindex(pool: &PgPool) {
    import_proof(pool, ("record", "raw-keyless", Some("proj-a")), &["e-1"]).await;
    exec(pool, "SELECT checklist.index_epic_reference_source('record', 'raw-keyless', 'proj-a', '{}'::jsonb)").await;
    let left = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_sources WHERE source_id = 'raw-keyless'",
    )
    .await;
    assert_eq!(left, 0, "the emptied source is removed from L3");
}

/// Advice 3: new dictionary strings get IDs in bytewise order, the lock order of their
/// unique index entries, whatever order the writer named them in.
async fn dictionary_order(pool: &PgPool) {
    exec(
        pool,
        "SELECT checklist.epic_ref_target_ids(ARRAY['zz-c', 'zz-a', 'zz-é', 'zz-b'])",
    )
    .await;
    let order: Vec<String> = sqlx::query_scalar(
        "SELECT target::text FROM checklist.epic_ref_targets WHERE target LIKE 'zz-%' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .expect("dictionary order");
    assert_eq!(order, ["zz-a", "zz-b", "zz-c", "zz-é"]);
}

/// Advice 5: objects.retain_until is masked from the index, so changing it reindexes
/// nothing, and the backfill masks it too (no drift on the objects walk).
async fn masked_retain_until(pool: &PgPool) {
    let before = count(pool, L0_FINGERPRINT).await;
    exec(pool, "UPDATE checklist.objects SET retain_until = retain_until + interval '1 day' WHERE display_name LIKE 'obj-%'").await;
    assert_eq!(
        count(pool, L0_FINGERPRINT).await,
        before,
        "retain_until is masked"
    );
    assert_live_matches(pool, "retain-until-masked").await;
    rebuild_and_validate(pool, "retain-until-backfilled").await;
    let drift = count(
        pool,
        "SELECT drift_sources FROM checklist.epic_ref_backfill WHERE source_table = 'objects'",
    )
    .await;
    assert_eq!(drift, 0, "the backfill masks retain_until like the trigger");
}

pub(crate) async fn phase_a_review_fixes() {
    let pool = seeded().await;
    rebuild_during_backfill(&pool).await;
    exec(&pool, "CALL checklist.epic_ref_backfill_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)").await;
    assert_live_matches(&pool, "backfill-after-stopped-run").await;
    keyless_reindex(&pool).await;
    assert_live_matches(&pool, "keyless-reindex").await;
    dictionary_order(&pool).await;
    masked_retain_until(&pool).await;
}
