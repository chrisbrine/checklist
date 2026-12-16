//! CL-696 and CL-691 (batch B2): worker statements find each job's operation
//! through the operations primary key and the unsettled-operation indexes, and
//! still act only on a job whose target is the operation ID's exact text, as
//! the text comparisons did before.

use super::*;
use crate::base::Lane;
use crate::queues::{Job, enqueue_job};
use checklist_store_admission::repair_semantic_commits;

macro_rules! admission_sql {
    ($path:literal) => {
        include_str!(concat!("../../../../checklist-store-admission/src/", $path))
    };
}

const REPAIR_OPERATIONS: &str = admission_sql!("operations/repair_operations.sql");
const REPAIR_JOBS: &str = admission_sql!("operations/repair_jobs.sql");
/// Partial indexes whose predicate bounds a scan without an index condition.
const PARTIAL: [&str; 3] = [
    "operations_active_idx",
    "operations_unsettled_idx",
    "worker_jobs_open_idx",
];

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn operation_lane_claims_only_exact_operation_targets() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    // The queued operation's job targets the canonical ID text. The jobs below
    // name the same operation in other spellings, or name none.
    let canonical = queued_operation(store).await.id;
    enqueue_spellings(store, canonical, "").await;

    let other = store
        .admission
        .claim_operation_jobs(Uuid::new_v4(), &["other_method"], 16);
    assert!(other.await.unwrap().is_empty());
    let leases = store
        .admission
        .claim_operation_jobs(Uuid::new_v4(), &[METHOD], 16)
        .await
        .unwrap();
    let targets: Vec<&str> = leases
        .iter()
        .map(|lease| lease.target_id.as_str())
        .collect();
    assert_eq!(targets, [canonical.to_string().as_str()]);
}

/// The semantic-commit repair (one operation, then every unsettled one at
/// restart) and the restart reconciliation of jobs change only the exact job.
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn repair_and_restart_settle_only_exact_operation_jobs() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (one, every, interrupted) = (
        queued_operation(store).await.id,
        queued_operation(store).await.id,
        queued_operation(store).await.id,
    );
    for (id, prefix) in [
        (one, "one-"),
        (every, "every-"),
        (interrupted, "interrupted-"),
    ] {
        enqueue_spellings(store, id, prefix).await;
    }
    commit_semantically(&fixture, &[one, every]).await;

    let (mut tx, _) = store.begin(Lane::Write).await.unwrap();
    assert_eq!(
        repair_semantic_commits(&mut tx, Some(one)).await.unwrap(),
        1
    );
    tx.commit().await.unwrap();
    assert_eq!(
        states(&fixture, one, "one-").await,
        settled("succeeded", "complete")
    );
    assert_eq!(
        states(&fixture, every, "every-").await,
        settled("queued", "ready")
    );

    store.admission.restart_operations().await.unwrap();
    assert_eq!(
        states(&fixture, every, "every-").await,
        settled("succeeded", "complete")
    );
    let failed = settled("failed", "suspended");
    assert_eq!(states(&fixture, interrupted, "interrupted-").await, failed);
    assert_eq!(
        states(&fixture, one, "one-").await,
        settled("succeeded", "complete")
    );
}

/// Each worker statement reads operations through an index condition or a
/// partial index, in its generic plan too, and uses the index named for it.
/// (The fixture's tables are nearly empty, so only `enable_seqscan = off`
/// makes a plan show which reads an index can serve.)
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn worker_statements_read_operations_through_indexes() {
    let fixture = Fixture::ordinary().await;
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let one = |sql: &str| format!("{sql}  AND o.id = $1");
    let (unsettled, active) = ("operations_unsettled_idx", "operations_active_idx");
    let (open, pkey) = ("worker_jobs_open_idx", "operations_pkey");
    let statements = [
        (REPAIR_OPERATIONS.to_owned(), vec![unsettled]),
        (one(REPAIR_OPERATIONS), vec![pkey, unsettled]),
        (REPAIR_JOBS.to_owned(), vec![open]),
        (
            one(REPAIR_JOBS),
            vec![open, "worker_jobs_kind_dedupe_key_key"],
        ),
        (
            admission_sql!("operations/reclaim_orphaned_requests.sql").to_owned(),
            vec![unsettled, active, pkey],
        ),
        (
            admission_sql!("operations/interrupt_unstarted_reports.sql").to_owned(),
            vec![active, unsettled],
        ),
        (
            admission_sql!("operations/next_exhausted.sql").to_owned(),
            vec![active, unsettled],
        ),
    ];
    for (sql, indexes) in &statements {
        let scans = generic_scans(&mut tx, sql).await;
        let unbounded = scans.iter().any(reads_all_operations);
        assert!(!unbounded, "unbounded read in {sql}: {scans:?}");
        let used = scans.iter().any(|scan| indexes.contains(&scan.2.as_str()));
        assert!(used, "none of {indexes:?} used in {sql}: {scans:?}");
    }
    tx.rollback().await.unwrap();
}

/// (node type, table, index, bounded by an index condition, a bitmap or a
/// partial index) of one plan node.
type Scan = (String, String, String, bool);

async fn generic_scans(db: &mut PgConnection, sql: &str) -> Vec<Scan> {
    // A generic plan leaves $n unbound, which only the simple protocol allows.
    let explain = format!("EXPLAIN (GENERIC_PLAN, FORMAT JSON) {sql}");
    let row = sqlx::raw_sql(AssertSqlSafe(explain))
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let plan: Value = sqlx::Row::get(&row, 0);
    let mut scans = Vec::new();
    plan_scans(&plan[0]["Plan"], &mut scans);
    scans
}

fn reads_all_operations((kind, table, _, bounded): &Scan) -> bool {
    table == "operations" && (kind == "Seq Scan" || !bounded)
}

/// Every scan of the plan below `node`. A bitmap index scan names no table.
fn plan_scans(node: &Value, found: &mut Vec<Scan>) {
    let text = |key: &str| node[key].as_str().unwrap_or_default().to_owned();
    let (kind, index) = (text("Node Type"), text("Index Name"));
    if kind.ends_with("Scan") && (!index.is_empty() || !text("Relation Name").is_empty()) {
        let bounded = !node["Index Cond"].is_null()
            || kind == "Bitmap Heap Scan"
            || PARTIAL.contains(&index.as_str());
        found.push((kind, text("Relation Name"), index, bounded));
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        plan_scans(child, found);
    }
}

/// Jobs that name the operation in spellings other than its canonical text, or
/// name no operation. `prefix` keeps their dedupe keys apart per operation.
async fn enqueue_spellings(store: &Store, operation: Uuid, prefix: &str) {
    let canonical = operation.to_string();
    let (mut tx, _) = store.begin(Lane::Write).await.unwrap();
    for (key, target) in spellings(&canonical, prefix) {
        let job = Job {
            kind: "operation",
            dedupe_key: &format!("{prefix}{key}"),
            project_id: None,
            machine_id: None,
            target_id: &target,
            target_generation: None,
        };
        enqueue_job(&mut tx, &job).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// The not-a-uuid job's target equals its dedupe key, as an operation job's
/// does, so a statement reaches its target before any dedupe filter drops it.
fn spellings(canonical: &str, prefix: &str) -> [(&'static str, String); 5] {
    [
        ("upper", canonical.to_uppercase()),
        ("braced", format!("{{{canonical}}}")),
        ("bare", canonical.replace('-', "")),
        ("not-a-uuid", format!("{prefix}not-a-uuid")),
        ("missing", Uuid::new_v4().to_string()),
    ]
}

/// Record each operation's command as semantically committed while the
/// operation itself stays queued, as a crash after the commit leaves it.
async fn commit_semantically(fixture: &Fixture, operations: &[Uuid]) {
    sqlx::query(
        "UPDATE checklist.commands c SET state = 'succeeded', semantic_committed = true,
             result = '{}'::jsonb, terminal_at = clock_timestamp()
         FROM checklist.operations o
         WHERE o.id = ANY($1) AND (c.principal, c.command_id) = (o.principal, o.command_id)",
    )
    .bind(operations)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

/// The operation's state, its canonical job's state, then the states of the
/// other spellings' jobs (which nothing here may change).
async fn states(fixture: &Fixture, operation: Uuid, prefix: &str) -> (String, String, Vec<String>) {
    let operation_state: String =
        sqlx::query_scalar("SELECT state FROM checklist.operations WHERE id = $1")
            .bind(operation)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let job = |key: String| {
        sqlx::query_scalar::<_, String>(
            "SELECT state FROM checklist.worker_jobs WHERE kind = 'operation' AND dedupe_key = $1",
        )
        .bind(key)
        .fetch_one(&fixture.pool)
    };
    let canonical = job(operation.to_string()).await.unwrap();
    let mut others = Vec::new();
    for (key, _) in spellings(&operation.to_string(), prefix) {
        others.push(job(format!("{prefix}{key}")).await.unwrap());
    }
    (operation_state, canonical, others)
}

fn settled(operation: &str, job: &str) -> (String, String, Vec<String>) {
    (operation.into(), job.into(), vec!["ready".to_owned(); 5])
}

async fn queued_operation(store: &Store) -> crate::admission::Operation {
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let wire_id = admit.command_id.to_string();
    let submission = command(&wire_id, Some(&admit), METHOD);
    operation(store.submit(&submission, &Policy, queue).await.unwrap())
}
