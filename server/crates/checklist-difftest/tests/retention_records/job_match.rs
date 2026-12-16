//! CL-696: the indexed storage-job match returns exactly what the walk of
//! every retained job returned, and the background worker reads use their
//! indexes instead of scanning `storage_job_items` and `operations`. CL-682:
//! the purge's receipt reread uses its writer indexes.

use super::identity_fixture::Fixture;
use super::job_sql::{JOB_EDGES, full_walk};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};

const CLAIM: &str = include_str!("../../../checklist-store-admission/src/queues/claim.sql");
const BACKUP_WAITERS: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/backup_waiters.sql");
const RECEIPTS_SINCE: &str = concat!(
    include_str!("../../../checklist-store-retention/src/retention_records/receipts_since.sql"),
    include_str!("../../../checklist-store-retention/src/retention_records/receipts_match.sql"),
);
type Edges = Vec<(String, Option<String>, String)>;

pub(crate) async fn indexed_job_match_equals_the_full_walk() {
    let f = Fixture::new().await;
    sqlx::raw_sql(include_str!("job_match_seed.sql"))
        .execute(&f.pool)
        .await
        .unwrap();
    let (long, prefix) = ("x".repeat(600), "x".repeat(256));
    let time = "2026-12-16T02:17:33.034663+00:00";
    let mut sets: Vec<Vec<&str>> = vec![
        vec!["att-1"],
        vec!["tok-a", "tok-key", "inner-key", "a2", "deep"],
        vec!["5", "true", "null", "b", "z", &long, &prefix, "ключ-🙂", ""],
        vec!["last_error_code", "details", "kind", "round_family"],
        vec!["ERR_X", "archive_cleanup", "project-identity", time],
        vec!["tok-excluded", "tok-excluded-key", "tok-excluded-item"],
        vec![],
    ];
    // More than 16 targets takes the wide-set branch of the walk.
    let absent: Vec<String> = (0..20).map(|n| format!("absent-{n}")).collect();
    sets.push(
        absent
            .iter()
            .map(String::as_str)
            .chain(["att-1", "ERR_X"])
            .collect(),
    );
    let (walk, mut db) = (full_walk(), f.pool.acquire().await.unwrap());
    let mut found = 0;
    for targets in &sets {
        let walked = edges(&mut db, &walk, targets, "UTC").await;
        let indexed = edges(&mut db, JOB_EDGES, targets, "UTC").await;
        assert_eq!(indexed, walked, "indexed match differs for {targets:?}");
        let zoned = edges(&mut db, JOB_EDGES, targets, "America/Denver").await;
        assert_eq!(zoned, walked, "time zone changed the match for {targets:?}");
        found += walked.len();
    }
    // The fixture exercises headers, items, keys, columns and exclusions.
    assert!(found >= 20, "the fixture matched only {found} edges");
}

/// The sorted (source, project, target) edges of `sql` in time zone `zone`.
async fn edges(db: &mut PgConnection, sql: &str, targets: &[&str], zone: &str) -> Edges {
    let set_zone = format!("SET TIME ZONE '{zone}'");
    sqlx::query(AssertSqlSafe(set_zone))
        .execute(&mut *db)
        .await
        .unwrap();
    let select = format!("SELECT source_id,project,target FROM ({sql}) e");
    let mut rows: Edges = sqlx::query_as(AssertSqlSafe(select))
        .bind(targets)
        .bind(10_000_i64)
        .fetch_all(&mut *db)
        .await
        .unwrap();
    rows.sort_unstable();
    rows
}

pub(crate) async fn worker_reads_use_their_indexes() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    // Leave each statement no choice but its indexes: a read without an index
    // condition stays only where no index can serve it, the shape refused here.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let targets = ["att-1", "ticket-1"];
    let walk = scans(&mut tx, explain(&full_walk()).bind(targets).bind(100_i64)).await;
    assert!(
        unbounded(&walk, "storage_jobs"),
        "missed the old walk: {walk:?}"
    );

    let matched = scans(&mut tx, explain(JOB_EDGES).bind(targets).bind(100_i64)).await;
    assert_bounded(&matched, &["storage_jobs", "storage_job_items"]);
    assert!(uses(&matched, "storage_jobs_reference_idx"));
    assert!(uses(&matched, "storage_job_items_reference_idx"));

    let waiters = scans(&mut tx, explain(BACKUP_WAITERS).bind(3_i64).bind(16_i64)).await;
    assert_bounded(&waiters, &["storage_job_items"]);
    assert!(uses(&waiters, "storage_job_items_backup_wait_idx"));

    let claim = explain(CLAIM)
        .bind("operation")
        .bind(None::<String>)
        .bind(16_i64);
    let claim = claim
        .bind(uuid::Uuid::nil())
        .bind(4_i32)
        .bind(["backup_create"]);
    let claim = scans(&mut tx, claim.bind(None::<uuid::Uuid>)).await;
    assert_bounded(&claim, &["operations"]);
    assert!(uses(&claim, "operations_pkey"));
    tx.rollback().await.unwrap();
}

/// CL-682: the purge's receipt reread under the corpus fence reads commands
/// and operations through their writer indexes, never every row.
pub(crate) async fn receipt_reread_uses_the_writer_indexes() {
    let f = Fixture::new().await;
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let reread = explain(RECEIPTS_SINCE)
        .bind("project-identity")
        .bind(["ticket-1"])
        .bind(100_i64)
        .bind("1")
        .bind(["owner"])
        .bind(["command-1"]);
    let reread = scans(&mut tx, reread).await;
    assert_bounded(&reread, &["commands", "operations"]);
    assert!(uses(&reread, "commands_write_xid_idx"), "{reread:?}");
    assert!(uses(&reread, "operations_write_xid_idx"), "{reread:?}");
    tx.rollback().await.unwrap();
}

type Query<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

fn explain(sql: &str) -> Query<'static> {
    sqlx::query(AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {sql}")))
}

/// One scan of a plan: node type, table, index and whether an index condition
/// (or, for a bitmap heap scan, its bitmap index scans) bounds what it reads.
#[derive(Debug)]
pub(super) struct Scan(pub String, pub String, pub String, pub bool);

pub(super) async fn scans(db: &mut PgConnection, explain: Query<'_>) -> Vec<Scan> {
    let row = explain.fetch_one(&mut *db).await.unwrap();
    let plan: Value = sqlx::Row::get(&row, 0);
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT i.indexrelid::regclass::text,c.relname::text FROM pg_index i
         JOIN pg_class c ON c.oid=i.indrelid WHERE c.relnamespace='checklist'::regnamespace",
    )
    .fetch_all(&mut *db)
    .await
    .unwrap();
    let mut found = Vec::new();
    walk(&plan[0]["Plan"], &tables, &mut found);
    found
}

fn walk(node: &Value, tables: &[(String, String)], found: &mut Vec<Scan>) {
    let text = |key: &str| node[key].as_str().unwrap_or_default().to_owned();
    let (kind, index) = (text("Node Type"), text("Index Name"));
    let table = tables
        .iter()
        .find(|(name, _)| name.trim_start_matches("checklist.") == index)
        .map_or_else(|| text("Relation Name"), |(_, table)| table.clone());
    // A ModifyTable node only writes the rows its scans found.
    if !table.is_empty() && kind.ends_with("Scan") {
        let bounded = !node["Index Cond"].is_null() || kind == "Bitmap Heap Scan";
        found.push(Scan(kind, table, index, bounded));
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        walk(child, tables, found);
    }
}

/// A read of `table` that neither an index condition nor the partial
/// backup-wait index (bounded by its predicate) bounds.
fn unbounded(scans: &[Scan], table: &str) -> bool {
    scans.iter().any(|Scan(kind, on, index, bounded)| {
        on == table
            && (kind == "Seq Scan" || !bounded && index != "storage_job_items_backup_wait_idx")
    })
}

fn uses(scans: &[Scan], index: &str) -> bool {
    scans.iter().any(|scan| scan.2 == index)
}

fn assert_bounded(scans: &[Scan], tables: &[&str]) {
    for table in tables {
        assert!(
            !unbounded(scans, table),
            "unbounded read of {table}: {scans:?}"
        );
    }
}
