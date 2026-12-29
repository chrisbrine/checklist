//! CL-769 / CL-803: the production L3-only write path (importer proofs, val_digest fast path
//! and invalidation) and the online L0 rollback rebuild from L3 (interleaved with concurrent
//! writes, validated against L3, and gated before readers may use L0 again).
use crate::fixture::{ARBITRARY, RANDOM_CHURN, RANDOM_INSERTS, SEED};
use crate::oracle::{
    assert_layouts_match, assert_rejected, count, exec, open, rebuilt_l0_diff, refresh_probes,
};
use sqlx::PgPool;

const IMPORTER: &str = "WITH named AS MATERIALIZED (
    SELECT DISTINCT e.id FROM checklist.epics e WHERE e.id::text=ANY($4::text[])
)
SELECT checklist.epic_ref_l3_add_values($1,$2,$3,ARRAY(SELECT n.id::text FROM named n))";

/// Writes interleaved with L0 rollback rebuild batches: token changes, project moves, inserts
/// and deletes on rows the rebuild has already passed and on rows it has not reached yet.
pub(crate) const CHURN: [&str; 6] = [
    "UPDATE checklist.workflow_records SET revision = revision + 1,
         details = jsonb_build_object('rev', (revision + 1)::text, 'e-1', 'PB-E1') WHERE id = 'wf-null'",
    "UPDATE checklist.workflow_records SET project_id = CASE WHEN project_id IS NULL THEN 'proj-a'
         WHEN project_id = 'proj-a' THEN 'proj-b' END WHERE id = 'wf-null'",
    "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
     SELECT 'wr-live-' || count(*), (ARRAY['proj-a', 'proj-b', NULL])[1 + count(*) % 3], 'note', 1, 'open',
            jsonb_build_object('e-1', 'PA-1', 'k' || count(*), 'v' || count(*))
     FROM checklist.workflow_records WHERE id LIKE 'wr-live-%'",
    "DELETE FROM checklist.workflow_records
     WHERE id = (SELECT min(id) FROM checklist.workflow_records WHERE id LIKE 'wr-%' AND id NOT LIKE 'wr-live-%')",
    "UPDATE checklist.tickets SET revision = revision + 1,
         details = jsonb_build_object('refs', jsonb_build_array('e-1', 'rev-' || revision))
     WHERE project_id = 'proj-b' AND id = 't-1'",
    "UPDATE checklist.workflow_records SET revision = revision + 1, details = refproto.random_doc(2)
     WHERE id = (SELECT max(id) FROM checklist.workflow_records WHERE id LIKE 'wr-%' AND id NOT LIKE 'wr-live-%')",
];

pub(crate) async fn import_proof(
    pool: &PgPool,
    (kind, id, project): (&str, &str, Option<&str>),
    candidates: &[&str],
) {
    sqlx::query(IMPORTER)
        .bind(kind)
        .bind(id)
        .bind(project)
        .bind(candidates)
        .execute(pool)
        .await
        .expect("importer Epic proof");
}

pub(crate) const L3_FINGERPRINT: &str =
    "SELECT (count(*) + coalesce(sum(hashtext(coalesce(source_project_id, '~')
    || '|' || source_kind || '|' || source_id || '|' || target)::bigint), 0))::bigint
    FROM l3_live.all_edges";

async fn e1_val_digest(pool: &PgPool) -> Option<Vec<u8>> {
    sqlx::query_scalar(
        "SELECT val_digest FROM checklist.epic_ref_sources
         WHERE source_project_id = 'proj-a' AND source_kind = 'record' AND source_id = 'e-1'",
    )
    .fetch_one(pool)
    .await
    .expect("e-1 val_digest")
}

async fn verify_e1_reindex_after_import(pool: &PgPool) {
    assert!(
        e1_val_digest(pool).await.is_none(),
        "epic_ref_l3_add_values must clear val_digest on an existing source"
    );
    let raw_targets = count(
        pool,
        "SELECT count(*) FROM checklist.epic_refs_from('record', 'raw-1', 'proj-a')",
    )
    .await;
    assert_eq!(raw_targets, 2, "only existing Epics are imported");

    let before_edges = count(pool, "SELECT count(*) FROM l3_live.all_edges").await;
    exec(
        pool,
        "UPDATE checklist.epics SET name = 'renamed' WHERE project_id = 'proj-a' AND id = 'e-1'",
    )
    .await;
    let after_edges = count(pool, "SELECT count(*) FROM l3_live.all_edges").await;
    assert_eq!(
        before_edges - 1,
        after_edges,
        "reindexing e-1 must drop the extra imported edge after val_digest invalidation"
    );
}

/// Move-import Epic proofs on L3-only: raw record IDs (no structural row), NULL scope,
/// val_digest cleared on existing sources, and extra edges dropped on subsequent reindex.
async fn importer_proofs_and_val_digest(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.epics (project_id, id, key, revision, name)
                VALUES ('proj-b', 'e-extra', 'PB-E2', 1, 'Extra')",
    )
    .await;
    assert_layouts_match(pool, "extra-epic").await;
    assert!(
        e1_val_digest(pool).await.is_some(),
        "L3 apply must record val_digest"
    );
    import_proof(
        pool,
        ("record", "raw-1", Some("proj-a")),
        &["e-1", "e-extra", "not-an-epic"],
    )
    .await;
    import_proof(pool, ("record", "raw-null", None), &["same-id"]).await;
    import_proof(
        pool,
        ("event", "same-id", Some("proj-a")),
        &["e-extra", "e-1"],
    )
    .await;
    import_proof(pool, ("record", "e-1", Some("proj-a")), &["e-extra"]).await;
    verify_e1_reindex_after_import(pool).await;
    verify_val_digest_skip(pool).await;
}

/// Reindexing an unchanged source hits the val_digest fast path with 0 edge mutations.
async fn verify_val_digest_skip(pool: &PgPool) {
    let mut tx = pool.begin().await.expect("val_digest tx");
    let before: (i64, i64) = sqlx::query_as(
        "SELECT n_tup_ins, n_tup_del FROM pg_stat_xact_user_tables
         WHERE relid = 'checklist.epic_ref_edges'::regclass",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "SELECT checklist.index_epic_reference_source(
             'record', 'e-1', 'proj-a',
             checklist.epic_reference_document('record', to_jsonb(e))
         ) FROM checklist.epics e WHERE e.project_id = 'proj-a' AND e.id = 'e-1'",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let after: (i64, i64) = sqlx::query_as(
        "SELECT n_tup_ins, n_tup_del FROM pg_stat_xact_user_tables
         WHERE relid = 'checklist.epic_ref_edges'::regclass",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (0, 0),
        "val_digest fast path must skip epic_ref_edges work on unchanged reindex"
    );
}

/// A write between L0 rollback rebuild batches: every seventh one a move-import Epic proof.
async fn churn(pool: &PgPool, round: usize) {
    if round % 7 == 6 {
        let id = format!("raw-live-{round}");
        import_proof(
            pool,
            ("record", id.as_str(), Some("proj-b")),
            &["e-1", "e-extra"],
        )
        .await;
    } else {
        exec(pool, CHURN[round % CHURN.len()]).await;
    }
}

pub(crate) async fn validate_l0_rebuild(pool: &PgPool) -> (i64, bool) {
    exec(
        pool,
        "CALL checklist.epic_ref_validate_run(batch => 4, pause_ratio => 0)",
    )
    .await;
    let differences = count(
        pool,
        "SELECT differences FROM checklist.epic_ref_validation_runs ORDER BY id DESC LIMIT 1",
    )
    .await;
    let validated = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_layout l
        JOIN checklist.epic_ref_validation_runs r ON r.id = l.l0_validated_run
        WHERE r.id = (SELECT max(id) FROM checklist.epic_ref_validation_runs)",
    )
    .await;
    (differences, validated == 1)
}

/// Complete an online L0 rollback rebuild from L3 and validate it at 0 differences.
pub(crate) async fn rebuild_l0_and_validate(pool: &PgPool) {
    exec(pool, "SELECT checklist.epic_ref_l0_rebuild_prepare()").await;
    exec(
        pool,
        "CALL checklist.epic_ref_l0_rebuild_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)",
    )
    .await;
    assert_eq!(rebuilt_l0_diff(pool).await, 0, "rebuilt L0 must match L3");
    assert_eq!(validate_l0_rebuild(pool).await, (0, true));
}

async fn interleaved_l0_rebuild(pool: &PgPool) {
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l0')", "55000").await;
    exec(pool, "SELECT checklist.epic_ref_l0_rebuild_prepare()").await;
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l0')", "55000").await;
    assert_rejected(
        pool,
        "CALL checklist.epic_ref_validate_run(batch => 4, pause_ratio => 0)",
        "55000",
    )
    .await;
    for round in 0..80 {
        if count(pool, "SELECT checklist.epic_ref_l0_rebuild_step(3)::bigint").await == 0 {
            break;
        }
        churn(pool, round).await;
    }
    exec(
        pool,
        "CALL checklist.epic_ref_l0_rebuild_run(batch => 10, pause_ratio => 0, max_wal_mb_per_s => 1000)",
    )
    .await;
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l0')", "55000").await;
    assert_eq!(
        rebuilt_l0_diff(pool).await,
        0,
        "interleaved L0 rebuild exact"
    );
    assert_eq!(validate_l0_rebuild(pool).await, (0, true));
}

async fn verify_rebuilt_l0_switch_and_writes(pool: &PgPool) {
    exec(pool, "SELECT checklist.epic_ref_set_readers('l0')").await;
    let reads_l3: bool = sqlx::query_scalar("SELECT checklist.epic_ref_reads_l3()")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!reads_l3, "readers must use rebuilt L0");
    exec(pool, CHURN[0]).await;
    import_proof(pool, ("record", "raw-on-l0", Some("proj-a")), &["e-1"]).await;
    assert_eq!(
        rebuilt_l0_diff(pool).await,
        0,
        "live writes on rebuilt L0 keep L0 and L3 equal"
    );
    assert_eq!(validate_l0_rebuild(pool).await, (0, true));
    exec(pool, "SELECT checklist.epic_ref_set_readers('l3')").await;
    refresh_probes(pool).await;
}

/// Online L0 rollback rebuild interleaved with concurrent writes, negative control on
/// corrupted rebuilt L0, gated switch to 'l0', live dual writes on 'l0', and switch back to 'l3'.
async fn online_l0_rollback_rebuild(pool: &PgPool) {
    interleaved_l0_rebuild(pool).await;
    exec(
        pool,
        "DELETE FROM checklist.epic_incoming_refs WHERE ctid IN (
             SELECT ctid FROM checklist.epic_incoming_refs LIMIT 1)",
    )
    .await;
    let (diffs, ok) = validate_l0_rebuild(pool).await;
    assert!(
        diffs >= 1 && !ok,
        "corrupted rebuilt L0 must fail validation"
    );
    assert_rejected(pool, "SELECT checklist.epic_ref_set_readers('l0')", "55000").await;
    rebuild_l0_and_validate(pool).await;
    verify_rebuilt_l0_switch_and_writes(pool).await;
}

pub(crate) async fn importer_backfill_and_validation() {
    let pool = open().await;
    for (step, sql) in [
        ("live-seed", SEED),
        ("live-arbitrary", ARBITRARY),
        ("live-random", RANDOM_INSERTS),
        ("live-churn", RANDOM_CHURN),
    ] {
        exec(&pool, sql).await;
        assert_layouts_match(&pool, step).await;
    }
    importer_proofs_and_val_digest(&pool).await;
    online_l0_rollback_rebuild(&pool).await;
}
