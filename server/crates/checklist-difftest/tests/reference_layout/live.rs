//! CL-769 phase A: the production L3 layout against `epic_incoming_refs` on the writer
//! paths the shadow prototypes do not model: the importer's Epic proofs, the rebuild, the
//! online backfill interleaved with writes, the operator switch and the validation runs.
use crate::fixture::{ARBITRARY, RANDOM_CHURN, RANDOM_INSERTS, SEED};
use crate::oracle::{
    LIVE, assert_layouts_match, assert_live_matches, assert_rejected, count, edge_diff, exec, open,
};
use sqlx::PgPool;

const IMPORTER: &str = include_str!(
    "../../../checklist-store-records/src/importer/statements/epic_proof_insert_epic_incoming_refs.sql"
);

/// Writes interleaved with backfill batches: token changes, project moves, inserts and
/// deletes on rows the backfill has already passed and on rows it has not reached yet.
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

async fn scalar(pool: &PgPool, sql: &str) -> Option<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|err| panic!("SQL failed: {err}\n{sql}"))
}

/// Move-import Epic proofs: raw record IDs (no structural row), NULL scope, and extras on
/// an event and on an Epic record that a later reindex of that row drops again.
async fn importer_proofs(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.epics (project_id, id, key, revision, name)
                VALUES ('proj-b', 'e-extra', 'PB-E2', 1, 'Extra')",
    )
    .await;
    assert_layouts_match(pool, "extra-epic").await;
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
    let proofs = assert_live_matches(pool, "importer-proofs").await;
    exec(
        pool,
        "UPDATE checklist.epics SET name = 'renamed' WHERE project_id = 'proj-a' AND id = 'e-1'",
    )
    .await;
    let reindexed = assert_live_matches(pool, "reindex-drops-extra").await;
    assert_eq!(
        proofs.edges - 1,
        reindexed.edges,
        "{proofs:?} {reindexed:?}"
    );
}

/// A write between backfill batches: every seventh one a move-import Epic proof.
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

/// One backfill batch of two rows of the first unfinished walk; false once all are done.
async fn backfill_batch(pool: &PgPool) -> bool {
    let walk = scalar(
        pool,
        "SELECT (SELECT source_table FROM checklist.epic_ref_backfill
                 WHERE NOT done ORDER BY ordinal LIMIT 1)",
    )
    .await;
    let Some(walk) = walk else { return false };
    exec(
        pool,
        &format!("SELECT checklist.epic_ref_backfill_step('{walk}', 2)"),
    )
    .await;
    true
}

/// Empty L3, then backfill it in small batches with a write between every two batches.
async fn interleaved_backfill(pool: &PgPool) {
    exec(
        pool,
        "SELECT checklist.epic_ref_l3_rebuild(); SELECT checklist.epic_ref_backfill_prepare()",
    )
    .await;
    assert!(edge_diff(pool, LIVE).await > 100, "rebuild must empty L3");
    for round in 0..400 {
        if !backfill_batch(pool).await {
            break;
        }
        churn(pool, round).await;
    }
    exec(pool, "CALL checklist.epic_ref_backfill_run(batch => 5, pause_ratio => 0, max_wal_mb_per_s => 1000)").await;
    let done = assert_live_matches(pool, "backfilled").await;
    let carried = count(
        pool,
        "SELECT sum(carried_edges)::bigint FROM checklist.epic_ref_backfill",
    )
    .await;
    let drift = count(
        pool,
        "SELECT sum(drift_sources)::bigint FROM checklist.epic_ref_backfill",
    )
    .await;
    let open = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_backfill WHERE NOT done",
    )
    .await;
    println!("CL-769 backfill carried={carried} drift={drift} {done:?}");
    assert!(
        carried >= 4 && drift >= 1 && open == 0,
        "carried={carried} drift={drift} open={open}"
    );
}

pub(crate) async fn validate(pool: &PgPool) -> (i64, bool) {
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
        JOIN checklist.epic_ref_validation_runs r ON r.id = l.validated_run
        WHERE r.id = (SELECT max(id) FROM checklist.epic_ref_validation_runs)",
    )
    .await;
    (differences, validated == 1)
}

/// A clean run validates; a lost L3 edge fails the next run and revokes the validation;
/// rebuild and backfill repair it.
async fn validation_runs(pool: &PgPool) {
    assert_eq!(validate(pool).await, (0, true));
    exec(
        pool,
        "DELETE FROM checklist.epic_ref_edges WHERE (source, target) IN (
                SELECT source, target FROM checklist.epic_ref_edges ORDER BY source DESC LIMIT 1)",
    )
    .await;
    let (differences, validated) = validate(pool).await;
    assert!(
        differences >= 1 && !validated,
        "a lost edge must fail validation"
    );
    exec(pool, "SELECT checklist.epic_ref_l3_rebuild()").await;
    exec(pool, "CALL checklist.epic_ref_backfill_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)").await;
    assert_eq!(validate(pool).await, (0, true));
}

/// Rebuild L3, backfill it completely and validate it at 0 differences.
pub(crate) async fn rebuild_and_validate(pool: &PgPool, step: &str) {
    exec(pool, "SELECT checklist.epic_ref_l3_rebuild()").await;
    exec(
        pool,
        "CALL checklist.epic_ref_backfill_run(batch => 50, pause_ratio => 0, max_wal_mb_per_s => 1000)",
    )
    .await;
    assert_live_matches(pool, step).await;
    assert_eq!(validate(pool).await, (0, true));
}

/// The operator switch: writes and importer proofs keep working on L0 alone, L3 goes stale,
/// validation refuses, and a rebuild with a new backfill restores parity.
async fn disabled_writes(pool: &PgPool) {
    exec(pool, "SELECT checklist.epic_ref_l3_disable()").await;
    exec(pool, CHURN[0]).await;
    import_proof(pool, ("record", "raw-disabled", Some("proj-a")), &["e-1"]).await;
    assert!(
        edge_diff(pool, LIVE).await > 0,
        "disabled L3 must not follow writes"
    );
    assert_rejected(
        pool,
        "CALL checklist.epic_ref_validate_run(batch => 4, pause_ratio => 0)",
        "55000",
    )
    .await;
    assert_rejected(
        pool,
        "CALL checklist.epic_ref_backfill_run(batch => 4, pause_ratio => 0)",
        "55000",
    )
    .await;
    rebuild_and_validate(pool, "re-enabled").await;
}

pub(crate) const L0_FINGERPRINT: &str =
    "SELECT (count(*) + coalesce(sum(hashtext(coalesce(source_project_id::text, '~')
    || '|' || source_kind || '|' || source_id::text || '|' || target::text)::bigint), 0))::bigint
    FROM checklist.epic_incoming_refs";
const L3_ROWS: &str = "SELECT (SELECT count(*) FROM checklist.epic_ref_targets)
    + (SELECT count(*) FROM checklist.epic_ref_sources) + (SELECT count(*) FROM checklist.epic_ref_edges)
    + (SELECT count(*) FROM checklist.epic_ref_shapes) + (SELECT count(*) FROM checklist.epic_ref_shape_keys)";

/// The Phase A rollback: retire stops L3 maintenance and empties L3 without touching
/// `epic_incoming_refs`; writes keep working; a rebuild and backfill bring L3 back.
async fn retired_layout(pool: &PgPool) {
    let before = count(pool, L0_FINGERPRINT).await;
    exec(pool, "SELECT checklist.epic_ref_l3_retire()").await;
    assert_eq!(
        count(pool, L0_FINGERPRINT).await,
        before,
        "retire must not touch L0"
    );
    assert_eq!(count(pool, L3_ROWS).await, 0, "retire empties L3");
    exec(pool, CHURN[2]).await;
    import_proof(pool, ("record", "raw-retired", Some("proj-a")), &["e-1"]).await;
    assert_eq!(count(pool, L3_ROWS).await, 0, "retired L3 stays empty");
    rebuild_and_validate(pool, "after-retire").await;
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
    importer_proofs(&pool).await;
    interleaved_backfill(&pool).await;
    validation_runs(&pool).await;
    disabled_writes(&pool).await;
    retired_layout(&pool).await;
}
