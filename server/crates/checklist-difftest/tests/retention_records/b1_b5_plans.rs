//! CL-691 batches B1 & B5: generic-plan index proof for migration `070229`
//! and rewritten retention, backup, missing-object, media-deletion, and export
//! queries, plus multi-hop ownership recursion coverage for `owned.sql`.

use super::identity_fixture::Fixture;
use super::job_match::{Scan, scans};
use sqlx::{AssertSqlSafe, PgConnection};

const OWNED: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/owned.sql");
const BACKUP_WAITERS: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/backup_waiters.sql");
const OBJECTS_ONE: &str = concat!(
    "WITH target_objects AS NOT MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE id=$8 AND project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
    ) ",
    include_str!("../../../checklist-store-retention/src/retention_records/objects.sql"),
);
const GENERATION_PAGE: &str =
    include_str!("../../../checklist-store-backup-records/src/generation_page.sql");
const MISSING_SELECTION: &str = concat!(
    include_str!("../../../checklist-object-operations/src/versions/missing/capture-authority.sql"),
    "\n",
    include_str!("../../../checklist-api-objects/src/object_routes/missing/selection.sql"),
);
const DELETION_EDGES: &str =
    include_str!("../../../checklist-store-media-decisions/src/engine/deletion_edges.sql");
const HISTORY_CANDIDATES: &str = include_str!(
    "../../../checklist-store-media-decisions/src/engine/deletion/history/candidates.sql"
);

async fn generic_scans(
    tx: &mut PgConnection,
    name: &str,
    types: &str,
    sql: &str,
    args: &str,
) -> Vec<Scan> {
    let prep = format!("PREPARE {name}{types} AS {sql}");
    sqlx::query(AssertSqlSafe(prep))
        .execute(&mut *tx)
        .await
        .unwrap();
    let exec = format!("EXPLAIN (FORMAT JSON) EXECUTE {name}{args}");
    scans(tx, sqlx::query(AssertSqlSafe(exec))).await
}

fn assert_uses(scans: &[Scan], index: &str, label: &str) {
    assert!(
        scans.iter().any(|scan| scan.2 == index),
        "{label}: expected index {index}, got {scans:?}"
    );
}

fn assert_uses_prefix(scans: &[Scan], needle: &str, label: &str) {
    assert!(
        scans.iter().any(|scan| scan.2.contains(needle)),
        "{label}: expected index containing {needle}, got {scans:?}"
    );
}

fn assert_no_seq(scans: &[Scan], tables: &[&str], label: &str) {
    for table in tables {
        assert!(
            !scans.iter().any(|s| s.0 == "Seq Scan" && s.1 == *table),
            "{label}: unexpected Seq Scan on {table}: {scans:?}"
        );
    }
}

async fn enable_generic_index_mode(tx: &mut PgConnection) {
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL plan_cache_mode = 'force_generic_plan'")
        .execute(&mut *tx)
        .await
        .unwrap();
}

async fn check_b1_ownership(tx: &mut PgConnection) {
    let owned = generic_scans(tx, "p_owned", "(text,text,bigint)", OWNED, "('p','t',100)").await;
    for idx in [
        "workflow_records_task_idx",
        "workflow_records_parent_scope_idx",
        "relations_source_idx",
        "human_requests_task_idx",
        "handoffs_task_idx",
    ] {
        assert_uses(&owned, idx, "owned.sql");
    }
    assert_no_seq(
        &owned,
        &[
            "workflow_records",
            "relations",
            "human_requests",
            "handoffs",
        ],
        "owned.sql",
    );
    let ign_sql =
        "SELECT checklist.epic_reference_source_id('object_references','record',to_jsonb(r))::text
         FROM checklist.object_references r WHERE project_id=$1 AND ticket_id=$2 AND NOT active";
    let ign = generic_scans(tx, "p_ign", "(text,text)", ign_sql, "('p','t')").await;
    assert_uses(&ign, "object_references_ticket_idx", "ignored_sources");
    assert_no_seq(&ign, &["object_references"], "ignored_sources");
}

async fn check_b1_objects_and_receipts(tx: &mut PgConnection) {
    let obj = generic_scans(
        tx,
        "p_obj",
        "(text,text,boolean,text[],bigint,uuid,text[],uuid)",
        OBJECTS_ONE,
        "('p','t',false,ARRAY[]::text[],100,NULL,ARRAY[]::text[],'00000000-0000-0000-0000-000000000001')",
    )
    .await;
    assert_uses(&obj, "transfer_grants_get_object_idx", "objects_one");
    assert_no_seq(&obj, &["objects", "transfer_grants"], "objects_one");

    let waiters = generic_scans(tx, "p_wait", "(bigint,bigint)", BACKUP_WAITERS, "(1,16)").await;
    assert_uses(
        &waiters,
        "storage_job_items_backup_wait_idx",
        "backup_waiters",
    );
    assert_uses(
        &waiters,
        "storage_job_descriptor_pages_pkey",
        "backup_waiters",
    );

    let ops_sql = "SELECT id::text FROM checklist.operations
         WHERE ROW(principal,command_id) IS DISTINCT FROM ROW($3::text,$4::text)
           AND (intent IS NOT NULL OR intent_payload_id IS NOT NULL)
           AND checklist.retention_references(intent,$1) ORDER BY id LIMIT $2";
    let ops = generic_scans(
        tx,
        "p_ops",
        "(text[],bigint,text,text)",
        ops_sql,
        "(ARRAY['t'],100,'a','c')",
    )
    .await;
    assert_uses(&ops, "operations_intent_idx", "receipts::projections");
    assert_no_seq(&ops, &["operations"], "receipts::projections");
}

pub(crate) async fn b1_ownership_and_objects_use_070229_indexes() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    enable_generic_index_mode(&mut tx).await;
    check_b1_ownership(&mut tx).await;
    check_b1_objects_and_receipts(&mut tx).await;
    tx.rollback().await.unwrap();
}

async fn check_b5_backup_and_missing(tx: &mut PgConnection) {
    let generations = generic_scans(
        tx,
        "p_gen",
        "(timestamptz,text,bigint)",
        GENERATION_PAGE,
        "(NULL,NULL,20)",
    )
    .await;
    assert_uses(
        &generations,
        "backup_capture_live_locator_idx",
        "generation_page",
    );

    let del_bo = generic_scans(
        tx,
        "p_delbo",
        "(text)",
        "DELETE FROM checklist.backup_objects WHERE backup_id=$1::checklist.entity_id",
        "('b')",
    )
    .await;
    assert_uses(&del_bo, "backup_objects_pkey", "delete_backup_objects");
    assert_no_seq(&del_bo, &["backup_objects"], "delete_backup_objects");

    let cap_page = generic_scans(
        tx,
        "p_cap",
        "(text,uuid,bigint)",
        "SELECT c.object_id,b.object_id IS NOT NULL FROM checklist.backup_capture_locators c
         LEFT JOIN checklist.backup_objects b ON b.backup_id=$1::checklist.entity_id AND b.object_id=c.object_id
         WHERE c.backup_id=$1::checklist.entity_id AND c.released_at IS NULL AND c.object_id>$2
         ORDER BY c.object_id LIMIT $3",
        "('b','00000000-0000-0000-0000-000000000001',256)",
    )
    .await;
    assert_uses(&cap_page, "backup_capture_live_locator_idx", "capture_page");
    assert_uses(&cap_page, "backup_objects_pkey", "capture_page");

    let miss = generic_scans(
        tx,
        "p_miss",
        "(text,text,text,text,text)",
        MISSING_SELECTION,
        "('p','source_capture','r',NULL,NULL)",
    )
    .await;
    assert_uses(&miss, "object_references_capture_idx", "missing/selection");
    assert_no_seq(&miss, &["object_references"], "missing/selection");
}

async fn check_b5_media_edges(tx: &mut PgConnection) {
    let edges = generic_scans(
        tx,
        "p_edges",
        "(text,text[],text[],text[],text[],text[],text)",
        DELETION_EDGES,
        "('p',ARRAY['r'],ARRAY[]::text[],ARRAY[]::text[],ARRAY['r'],NULL,NULL)",
    )
    .await;
    assert_uses(&edges, "epic_ref_targets_target_key", "deletion_edges");
    assert_uses(&edges, "epic_ref_edges_target_idx", "deletion_edges");
    assert_no_seq(
        &edges,
        &[
            "epic_ref_targets",
            "epic_ref_edges",
            "epic_ref_sources",
            "epic_ref_shape_keys",
            "objects",
        ],
        "deletion_edges",
    );
}

async fn check_b5_media_and_export(tx: &mut PgConnection) {
    check_b5_media_edges(tx).await;

    let hist = generic_scans(
        tx,
        "p_hist",
        "(text,jsonb,text,text,text[],bigint,text)",
        HISTORY_CANDIDATES,
        "('p','[[\"r\",\"media_round\"]]','a','c',ARRAY[]::text[],257,NULL)",
    )
    .await;
    assert_uses(&hist, "operations_intent_idx", "history/candidates");
    assert_uses_prefix(&hist, "_project_id_seq_idx2", "history/candidates");
    assert_no_seq(
        &hist,
        &["operations", "events_default"],
        "history/candidates",
    );

    let exp_jobs = generic_scans(
        tx,
        "p_expj",
        "(text)",
        "SELECT to_jsonb(j) FROM checklist.storage_jobs j WHERE project_id=$1
         AND (kind='media_attachment_owner' OR kind='attachment_import'
             AND jsonb_typeof(details->'attachment_owner_id')='string') ORDER BY id LIMIT 30001",
        "('p')",
    )
    .await;
    assert_uses(
        &exp_jobs,
        "storage_jobs_media_owner_idx",
        "export_storage_job",
    );
    assert_no_seq(&exp_jobs, &["storage_jobs"], "export_storage_job");

    let audit = generic_scans(
        tx,
        "p_audit",
        "(text,text,text)",
        "SELECT EXISTS(SELECT FROM checklist.event_ids i
          JOIN checklist.events e ON (e.occurred_at,e.seq)=(i.occurred_at,i.seq)
          WHERE i.id=($2::text COLLATE \"C\") AND e.project_id=$1 AND e.entity_id=$3 AND e.kind='project_imported')",
        "('p','e','r')",
    )
    .await;
    assert_uses(
        &audit,
        "event_ids_id_seq_occurred_at_key",
        "workflow_audit_exists",
    );
}

pub(crate) async fn b5_backup_missing_media_export_use_indexes() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    enable_generic_index_mode(&mut tx).await;
    check_b5_backup_and_missing(&mut tx).await;
    check_b5_media_and_export(&mut tx).await;
    tx.rollback().await.unwrap();
}

pub(crate) async fn b1_owned_rows_reaches_multihop_workflow_and_both_relation_sides() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,retired,updated_at)
         VALUES ('project-identity','st-own',1,'OwnTodo','todo','#000000',99,false,now());
         INSERT INTO checklist.epics(project_id,id,revision,key,name,archived,created_at,updated_at)
         VALUES ('project-identity','ep-own',1,'OWN-E1','OwnEpic',false,now(),now());
         INSERT INTO checklist.tickets(project_id,id,revision,key,epic_id,status_id,title,brief,kind,readiness,priority,sort_order,archived,trashed,purged,created_at,updated_at)
         VALUES ('project-identity','t-own-1',1,'OWN-1','ep-own','st-own','One','','task','ready','normal',1,false,false,false,now(),now()),
                ('project-identity','t-own-2',1,'OWN-2','ep-own','st-own','Two','','task','ready','normal',2,false,false,false,now(),now());
         INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at)
         VALUES ('project-identity','rel-out',1,'t-own-1','t-own-2','blocks',false,'active',now()),
                ('project-identity','rel-in',1,'t-own-2','t-own-1','relates_to',false,'active',now());
         INSERT INTO checklist.workflow_records(project_id,id,revision,family,task_id,parent_id,state,details,created_at)
         VALUES ('project-identity','wf-1',1,'checkpoint','t-own-1',NULL,'active','{}',now()),
                ('project-identity','wf-2',1,'checkpoint',NULL,'wf-1','active','{}',now()),
                ('project-identity','wf-3',1,'checkpoint',NULL,'wf-2','active','{}',now());",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let rows: Vec<(String, String, Option<String>, String, String)> = sqlx::query_as(OWNED)
        .bind("project-identity")
        .bind("t-own-1")
        .bind(100_i64)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    for expected in ["rel-out", "wf-1", "wf-2", "wf-3"] {
        assert!(
            ids.contains(&expected),
            "owned.sql missed {expected}: {ids:?}"
        );
    }
    assert!(
        !ids.contains(&"rel-in"),
        "owned.sql must not claim incoming relations: {ids:?}"
    );
    tx.rollback().await.unwrap();
}
