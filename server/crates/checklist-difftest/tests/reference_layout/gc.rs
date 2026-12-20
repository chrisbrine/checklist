//! CL-803 phase C: post-retirement guards (L3 cannot be disabled/reset while L0 is retired,
//! operator routines revoked from PUBLIC), preserved Phase A review fixes, and orphan
//! dictionary/shape garbage collection (including lock-conflict retries).
use crate::cutover::seeded;
use crate::fixture::SEED;
use crate::gates::assert_refused;
use crate::live::{L3_FINGERPRINT, import_proof, rebuild_l0_and_validate};
use crate::oracle::{assert_layouts_match, count, exec, open};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;

const ORPHAN_SHAPES: &str = "SELECT count(*) FROM checklist.epic_ref_shapes h
    WHERE NOT EXISTS (SELECT 1 FROM checklist.epic_ref_sources s WHERE s.shape = h.id)";
const ORPHAN_SHAPE_KEYS: &str = "SELECT count(*) FROM checklist.epic_ref_shape_keys k
    WHERE NOT EXISTS (SELECT 1 FROM checklist.epic_ref_shapes h WHERE h.id = k.shape)";
const ORPHAN_TARGETS: &str = "SELECT count(*) FROM checklist.epic_ref_targets t
    WHERE NOT EXISTS (SELECT 1 FROM checklist.epic_ref_edges e WHERE e.target = t.id)
      AND NOT EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys k WHERE k.target = t.id)";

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

async fn masked_retain_until(pool: &PgPool) {
    let before = count(pool, L3_FINGERPRINT).await;
    exec(
        pool,
        "UPDATE checklist.objects SET retain_until = retain_until + interval '1 day'
         WHERE display_name LIKE 'obj-%'",
    )
    .await;
    assert_eq!(
        count(pool, L3_FINGERPRINT).await,
        before,
        "retain_until is masked"
    );
}

async fn retired_guards_and_privileges(pool: &PgPool) {
    for (sql, msg) in [
        (
            "SELECT checklist.epic_ref_l3_disable()",
            "cannot disable L3",
        ),
        ("SELECT checklist.epic_ref_l3_rebuild()", "cannot reset L3"),
        ("SELECT checklist.epic_ref_l3_retire()", "cannot reset L3"),
        ("SELECT checklist.epic_ref_backfill_prepare()", "retired"),
        (
            "CALL checklist.epic_ref_validate_run(batch => 4, pause_ratio => 0)",
            "retired",
        ),
        (
            "SELECT checklist.epic_ref_l0_retirement_check()",
            "already retired",
        ),
        ("SELECT checklist.epic_ref_set_readers('l0')", "retired"),
        ("SELECT checklist.epic_ref_l0_rebuild_step(0)", "at least 1"),
        ("SELECT checklist.epic_ref_gc_orphans_step(0)", "at least 1"),
    ] {
        let code = if msg == "at least 1" {
            "22023"
        } else {
            "55000"
        };
        assert_refused(pool, sql, code, msg).await;
    }

    for routine in [
        "checklist.epic_ref_l0_rebuild_prepare()",
        "checklist.epic_ref_l0_rebuild_step(integer)",
        "checklist.epic_ref_l0_rebuild_run(integer,double precision,double precision,integer)",
        "checklist.epic_ref_install_dual_readers()",
        "checklist.epic_ref_gc_orphans_step(integer)",
        "checklist.epic_ref_gc_orphans_run(integer,double precision,integer)",
    ] {
        let public_exec: bool =
            sqlx::query_scalar("SELECT has_function_privilege('public', $1, 'EXECUTE')")
                .bind(routine)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(!public_exec, "{routine} must be revoked from PUBLIC");
    }
}

async fn assert_zero_orphans(pool: &PgPool, step: &str) {
    assert_eq!(count(pool, ORPHAN_SHAPES).await, 0, "{step}: shapes");
    assert_eq!(
        count(pool, ORPHAN_SHAPE_KEYS).await,
        0,
        "{step}: shape_keys"
    );
    assert_eq!(count(pool, ORPHAN_TARGETS).await, 0, "{step}: targets");
    assert_layouts_match(pool, step).await;
}

/// Seed orphan shapes (with unique & shared keys) and orphan value targets, run stepped and
/// procedural GC, verify all orphans are reclaimed and live data matches the oracle.
async fn verify_orphan_gc(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         SELECT 'gc-temp-' || g, 'proj-a', 'note', 1, 'open',
                jsonb_build_object('gc_unique_key_' || g, 'gc_unique_val_' || g, 'shared_k', 'e-1')
         FROM generate_series(1, 8) g",
    )
    .await;
    assert_layouts_match(pool, "before-gc-delete").await;
    exec(
        pool,
        "DELETE FROM checklist.workflow_records WHERE id LIKE 'gc-temp-%'",
    )
    .await;
    assert_layouts_match(pool, "after-gc-delete").await;

    let (shapes_before, targets_before) = (
        count(pool, ORPHAN_SHAPES).await,
        count(pool, ORPHAN_TARGETS).await,
    );
    assert!(
        shapes_before >= 8 && targets_before >= 8,
        "expected orphan shapes ({shapes_before}) and targets ({targets_before})"
    );

    let step: (i32, i32, bool) = sqlx::query_as(
        "SELECT shapes_deleted, targets_deleted, done FROM checklist.epic_ref_gc_orphans_step(2)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(step, (2, 0, false), "first batch deletes 2 shapes");

    exec(
        pool,
        "CALL checklist.epic_ref_gc_orphans_run(batch => 3, pause_ratio => 0)",
    )
    .await;
    assert_zero_orphans(pool, "after-orphan-gc").await;
}

/// Hold epic_reference_fence FOR SHARE briefly in another session; GC retries past the 200 ms
/// lock_timeout and completes once the fence releases.
async fn verify_gc_lock_conflict_retry(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         VALUES ('gc-lock-1', 'proj-a', 'note', 1, 'open', '{\"gc_lock_k\":\"gc_lock_v\"}');
         DELETE FROM checklist.workflow_records WHERE id = 'gc-lock-1';",
    )
    .await;
    assert!(count(pool, ORPHAN_SHAPES).await >= 1);

    let options = pool.connect_options();
    let mut holder = PgConnection::connect_with(&options).await.expect("holder");
    let mut tx = holder.begin().await.expect("holder tx");
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .execute(&mut *tx)
        .await
        .unwrap();

    let mut runner = PgConnection::connect_with(&options).await.expect("gc conn");
    let gc_task = tokio::spawn(async move {
        sqlx::raw_sql("CALL checklist.epic_ref_gc_orphans_run(batch => 10, pause_ratio => 0)")
            .execute(&mut runner)
            .await
    });
    tokio::time::sleep(Duration::from_millis(350)).await;
    tx.rollback().await.unwrap();
    gc_task.await.expect("gc join").expect("gc retry");
    assert_zero_orphans(pool, "after-gc-retry").await;
}

async fn refs_to(pool: &PgPool, target: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.epic_refs_to($1)")
        .bind(target)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn rollback_refuses_before_l0_reader_switch(pool: &PgPool) -> i64 {
    exec(pool, "SELECT checklist.epic_ref_l0_rebuild_prepare()").await;
    let stale = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_layout
         WHERE validated_run IS NOT NULL OR l0_validated_run IS NOT NULL",
    )
    .await;
    assert_eq!(stale, 0, "rebuild_prepare clears validation runs");
    rebuild_l0_and_validate(pool).await;
    let before = refs_to(pool, "e-1").await;
    assert!(before > 0, "expected seeded references to e-1");
    for (sql, msg) in [
        (
            "SELECT checklist.epic_ref_l3_disable()",
            "cannot disable L3",
        ),
        ("SELECT checklist.epic_ref_l3_retire()", "cannot reset L3"),
        ("SELECT checklist.epic_ref_l3_rebuild()", "cannot reset L3"),
        (
            "SELECT checklist.epic_ref_l3_reset(true)",
            "cannot reset L3",
        ),
    ] {
        assert_refused(pool, sql, "55000", msg).await;
    }
    assert_eq!(
        refs_to(pool, "e-1").await,
        before,
        "readers stay intact on L3"
    );
    before
}

async fn verify_l0_readers_after_disable(pool: &PgPool, before: i64) {
    exec(pool, "SELECT checklist.epic_ref_set_readers('l0')").await;
    exec(pool, "SELECT checklist.epic_ref_l3_disable()").await;
    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         VALUES ('f1-after-disable', 'proj-a', 'note', 1, 'open',
                 '{\"epic_id\":\"e-1\",\"new_target\":\"f1-live-target\"}')",
    )
    .await;
    assert_eq!(refs_to(pool, "e-1").await, before + 1);
    let (kind, src, proj): (String, String, Option<String>) = sqlx::query_as(
        "SELECT source_kind, source_id, source_project_id
         FROM checklist.epic_refs_to('f1-live-target')",
    )
    .fetch_one(pool)
    .await
    .expect("L0 epic_refs_to returns newly inserted row");
    let from: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.epic_refs_from($1, $2, $3)")
        .bind(&kind)
        .bind(&src)
        .bind(&proj)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(from >= 2, "epic_refs_from sees L0 write after L3 disable");
}

async fn verify_l0_readers_after_reset_and_retire(pool: &PgPool) {
    let set_l3 = "SELECT checklist.epic_ref_set_readers('l3')";
    assert_refused(pool, set_l3, "55000", "L3").await;
    exec(pool, "SELECT checklist.epic_ref_l3_reset(true)").await;
    let sources = count(pool, "SELECT count(*) FROM checklist.epic_ref_sources").await;
    assert_eq!(sources, 0);
    assert_eq!(refs_to(pool, "f1-live-target").await, 1);
    assert_refused(pool, set_l3, "55000", "validation").await;
    exec(pool, "SELECT checklist.epic_ref_l3_retire()").await;
    assert_eq!(refs_to(pool, "f1-live-target").await, 1);
}

pub(crate) async fn phase_c_guards_and_fixes() {
    let pool = seeded().await;
    keyless_reindex(&pool).await;
    dictionary_order(&pool).await;
    masked_retain_until(&pool).await;
    retired_guards_and_privileges(&pool).await;
    let before = rollback_refuses_before_l0_reader_switch(&pool).await;
    verify_l0_readers_after_disable(&pool, before).await;
    verify_l0_readers_after_reset_and_retire(&pool).await;
}

pub(crate) async fn orphan_gc_reclaims_shapes_and_targets() {
    let pool = open().await;
    exec(&pool, SEED).await;
    assert_layouts_match(&pool, "gc-seed").await;
    verify_orphan_gc(&pool).await;
    verify_gc_lock_conflict_retry(&pool).await;
}
