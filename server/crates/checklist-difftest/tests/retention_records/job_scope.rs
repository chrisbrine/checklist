//! CL-698: the storage-job match reads only the items of retained jobs, every
//! writer stores which items those are, and the planner's estimate of the token
//! probes does not grow with the number of targets.

use super::identity_fixture::{Fixture, PROJECT};
use super::job_sql::{JOB_EDGES, full_walk};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};

const ITEMS_INDEX: &str = "storage_job_items_reference_idx";
const HEADERS_INDEX: &str = "storage_jobs_reference_idx";
type Edges = Vec<(String, Option<String>, String)>;

/// A retained job with one item naming `shared-target`, and a job of each
/// excluded kind with 40 items naming it.
const SEED: &str = "
INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details) VALUES
    ('scope-import',$1,1,'attachment_import','quarantined','{}'),
    ('scope-delete',$1,1,'ticket_object_delete','completed','{}'),
    ('scope-pass',$1,1,'ticket_cleanup_pass','completed','{}');
INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
SELECT job, 'objects', n, 'removed', jsonb_build_object('owner_ids', jsonb_build_array('shared-target', job || n))
FROM (VALUES ('scope-import', 1), ('scope-delete', 40), ('scope-pass', 40)) jobs(job, items),
     generate_series(1, items) n;";

/// Writes that try to store the wrong flag: explicit values in both directions,
/// a flipped flag and an item moved to an excluded job.
const MISFLAGGED: &str = "
INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor,reference_match)
VALUES ('scope-delete','claimed',1,'{}',true),('scope-import','claimed',1,'{}',false);
UPDATE checklist.storage_job_items SET reference_match = NOT reference_match
 WHERE job_id IN ('scope-delete','scope-pass') AND ordinal = 2;
UPDATE checklist.storage_job_items SET job_id = 'scope-pass'
 WHERE job_id = 'scope-import' AND section = 'claimed';";

/// One statement writes a job, then its item: the trigger sees the job.
const JOB_FIRST: &str = "
WITH job AS (INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
    VALUES ('scope-job-first',$1,1,'ticket_object_delete','completed','{}') RETURNING id)
INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor)
SELECT id,'objects',1,'{\"owner_ids\":[\"shared-target\"]}' FROM job;";

/// One statement writes an item, then its job: the trigger cannot see the job.
const ITEM_FIRST: &str = "
WITH item AS (INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor)
    VALUES ('scope-item-first','objects',1,'{\"owner_ids\":[\"shared-target\"]}') RETURNING job_id)
INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
SELECT job_id,$1,1,'ticket_object_delete','completed','{}' FROM item;";

/// 400 retained headers and 2,000 of their items, so the estimates are not trivial.
const ESTIMATE_SEED: &str = "
INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
SELECT 'estimate-' || n, $1, 1, 'attachment_import', 'quarantined',
       jsonb_build_object('attachment_id', 'att-' || n) FROM generate_series(1, 400) n;
INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
SELECT 'estimate-' || (n % 400 + 1), 'objects', n, 'removed', jsonb_build_object('id', 'item-' || n)
FROM generate_series(1, 2000) n;";

pub(crate) async fn excluded_job_items_stay_out_of_the_token_probe() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    seed(&mut tx, SEED).await;
    let targets = ["shared-target"];
    let plan = plan(&mut tx, "EXPLAIN (ANALYZE, FORMAT JSON)", &targets).await;
    let probe = node(&plan, ITEMS_INDEX).expect("the match probes the item token index");
    assert_eq!(
        probe["Actual Rows"].as_f64(),
        Some(1.0),
        "items of excluded jobs entered the candidate set: {probe}"
    );
    let matched = exact_edges(&mut tx, &targets).await;
    assert_eq!(matched.len(), 1, "only the retained item names the target");
    tx.rollback().await.unwrap();
}

/// The flag follows the job's kind whatever a writer stores, and only an item
/// written before its job is read conservatively.
pub(crate) async fn every_writer_stores_whether_the_match_reads_an_item() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    seed(&mut tx, SEED).await;
    seed(&mut tx, MISFLAGGED).await;
    assert_eq!(wrong_flags(&mut tx).await, 0);
    change_kinds(&mut tx).await;
    same_statement_writes(&mut tx).await;
    tx.rollback().await.unwrap();
}

async fn change_kinds(db: &mut PgConnection) {
    for kind in ["ticket_object_delete", "attachment_import"] {
        sqlx::query("UPDATE checklist.storage_jobs SET kind=$1 WHERE id='scope-import'")
            .bind(kind)
            .execute(&mut *db)
            .await
            .unwrap();
        assert_eq!(wrong_flags(db).await, 0, "after a change to {kind}");
    }
}

async fn same_statement_writes(db: &mut PgConnection) {
    seed(db, JOB_FIRST).await;
    assert_eq!(wrong_flags(db).await, 0);
    seed(db, ITEM_FIRST).await;
    let read: bool = sqlx::query_scalar(
        "SELECT reference_match FROM checklist.storage_job_items WHERE job_id='scope-item-first'",
    )
    .fetch_one(&mut *db)
    .await
    .unwrap();
    assert!(read, "an item whose job is not visible yet is read");
    exact_edges(db, &["shared-target"]).await;
}

/// Items whose flag differs from "the job is retained".
async fn wrong_flags(db: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.storage_job_items i JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE i.reference_match <> (j.kind NOT IN ('ticket_object_delete','ticket_cleanup_pass'))",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

/// A custom plan folded a constant key list into an estimate that grew with
/// the number of targets, until the planner tokenized every row (production,
/// 16 Dec 2026: a ticket with 568 owned IDs).
pub(crate) async fn token_probe_estimates_ignore_the_target_count() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    seed(&mut tx, ESTIMATE_SEED).await;
    let wide: Vec<String> = (0..600).map(|n| format!("target-{n}")).collect();
    let wide: Vec<&str> = wide.iter().map(String::as_str).collect();
    let one = plan(&mut tx, "EXPLAIN (FORMAT JSON)", &["target-0"]).await;
    let many = plan(&mut tx, "EXPLAIN (FORMAT JSON)", &wide).await;
    for index in [ITEMS_INDEX, HEADERS_INDEX] {
        let rows = |plan: &Value| node(plan, index).map(|probe| probe["Plan Rows"].clone());
        assert!(rows(&one).is_some(), "the match probes {index}");
        assert_eq!(
            rows(&many),
            rows(&one),
            "{index} estimate grew with the targets"
        );
    }
    tx.rollback().await.unwrap();
}

/// Run each statement of `sql`, binding the fixture project to `$1`.
async fn seed(db: &mut PgConnection, sql: &str) {
    for statement in sql.split_terminator(';').filter(|s| !s.trim().is_empty()) {
        let query = sqlx::query(AssertSqlSafe(statement.to_owned()));
        let query = if statement.contains("$1") {
            query.bind(PROJECT)
        } else {
            query
        };
        query.execute(&mut *db).await.unwrap();
    }
}

/// The JSON plan of the match for `targets`. A small table would be read whole,
/// so sequential scans are off: the probe is the path production takes.
async fn plan(db: &mut PgConnection, explain: &str, targets: &[&str]) -> Value {
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *db)
        .await
        .unwrap();
    let row = sqlx::query(AssertSqlSafe(format!("{explain} {JOB_EDGES}")))
        .bind(targets)
        .bind(100_i64)
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let plan: Value = sqlx::Row::get(&row, 0);
    sqlx::query("SET LOCAL enable_seqscan = on")
        .execute(db)
        .await
        .unwrap();
    plan[0]["Plan"].clone()
}

/// The first plan node that reads `index`.
fn node<'a>(plan: &'a Value, index: &str) -> Option<&'a Value> {
    if plan["Index Name"] == index {
        return Some(plan);
    }
    plan["Plans"]
        .as_array()?
        .iter()
        .find_map(|child| node(child, index))
}

/// The match's edges for `targets`, after checking them against the full walk.
async fn exact_edges(db: &mut PgConnection, targets: &[&str]) -> Edges {
    let matched = edges(db, JOB_EDGES, targets).await;
    assert_eq!(matched, edges(db, &full_walk(), targets).await);
    matched
}

async fn edges(db: &mut PgConnection, sql: &str, targets: &[&str]) -> Edges {
    let select = format!("SELECT source_id,project,target FROM ({sql}) e ORDER BY 1,2,3");
    sqlx::query_as(AssertSqlSafe(select))
        .bind(targets)
        .bind(100_i64)
        .fetch_all(db)
        .await
        .unwrap()
}
