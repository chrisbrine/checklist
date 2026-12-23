//! CL-776: an Epic deletion removes its history events' reference rows once per statement
//! (070251, statement trigger `epic_ref_gone`), not once per event. A 10,000-event Epic
//! (10,001 keys) deletes inside the 250 ms budget, the same source IDs in other project
//! scopes keep their edges, both layouts stay equal, and an unproven history event refuses.
//! The 250 ms timing is an opt-in gate for an isolated window (CL-798).
use super::Server;
use super::epic_delete_keys::{
    WIDEST, assert_deleted, delete, epic_with_history, kept, new_project,
};
use checklist_store_projects::{Actor, epics};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Statistics for every table the deletion reads or deletes from, so the plans are the ones a
/// populated store gets (CL-798).
const ANALYZE: &str =
    "VACUUM (ANALYZE) checklist.epic_incoming_refs, checklist.epic_unproven_sources,
    checklist.epic_ref_sources, checklist.epic_ref_edges, checklist.events";

/// A target that is no Epic key, so edges to it never block the deletion.
const BYSTANDER: &str = "cl776-bystander";

/// Edge rows in which `epic_incoming_refs` and the L3 tables differ.
const LAYOUT_DIFF: &str = r#"WITH l0 AS (
    SELECT source_project_id::text, source_kind::text, source_id::text, target::text
    FROM checklist.epic_incoming_refs
), l3 AS (
    SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
    FROM checklist.epic_ref_edges e
    JOIN checklist.epic_ref_sources s ON s.id = e.source
    JOIN checklist.epic_ref_targets t ON t.id = e.target
    UNION ALL
    SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
    FROM checklist.epic_ref_sources s
    JOIN checklist.epic_ref_shape_keys k ON k.shape = s.shape
    JOIN checklist.epic_ref_targets t ON t.id = k.target
)
SELECT count(*) FROM ((SELECT * FROM l0 EXCEPT ALL SELECT * FROM l3)
    UNION ALL (SELECT * FROM l3 EXCEPT ALL SELECT * FROM l0)) d"#;

/// The Epic's own sources ($2 its record, $3 its history events) in its project $1 that L0,
/// L3 and `epic_unproven_sources` still hold.
const LEFT: &str = "SELECT
    (SELECT count(DISTINCT (source_kind, source_id)) FROM checklist.epic_incoming_refs
     WHERE source_project_id = $1 AND ((source_kind = 'record' AND source_id = $2)
        OR (source_kind = 'event' AND source_id = ANY($3)))),
    (SELECT count(*) FROM checklist.epic_ref_sources
     WHERE source_project_id = $1 AND ((source_kind = 'record' AND source_id = $2)
        OR (source_kind = 'event' AND source_id = ANY($3)))),
    (SELECT count(*) FROM checklist.epic_unproven_sources
     WHERE source_project_id = $1 AND source_kind = 'event' AND source_id = ANY($3))";

const BYSTANDERS: &str = "SELECT
    (SELECT count(*) FROM checklist.epic_incoming_refs WHERE target = $1),
    (SELECT count(*) FROM checklist.epic_ref_edges e
     JOIN checklist.epic_ref_targets t ON t.id = e.target WHERE t.target = $1)";

/// The history deletion and the Epic row deletion, as `epics::delete` runs them, without its
/// wall-clock budget (the timing gate below measures that).
const UNTIMED_DELETE: [&str; 2] = [
    "DELETE FROM checklist.events WHERE project_id=$1 AND entity_id=$2",
    "DELETE FROM checklist.epics WHERE project_id=$1 AND id=$2",
];

#[tokio::test]
async fn epic_history_delete_of_ten_thousand_events_stays_exact() {
    let server = Server::start().await;
    let (project, epic, history) = wide_epic(&server).await;
    let pool = &server.fixture.pool;
    assert_one_statement_trigger(pool, &project, &epic).await;
    let mut tx = pool.begin().await.unwrap();
    for sql in UNTIMED_DELETE {
        let query = sqlx::query(sql).bind(&project).bind(&epic);
        query.execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert_exact_after(pool, &project, &epic, &history).await;
}

/// CL-776 acceptance: one deletion attempt of 10,000 events fits its 250 ms budget. A wall
/// clock on a shared host is not a gate (a reviewer saw 261 ms at load average 20.7), so this
/// runs on purpose in an isolated window (CL-798), with statistics, a warm cache and no dirty
/// pages left by the previous attempt, as a store between deletions has.
#[tokio::test]
#[ignore = "CL-776 250 ms budget timing gate: run with --ignored in an isolated heavy-job window"]
async fn epic_delete_of_ten_thousand_events_fits_the_budget() {
    let server = Server::start().await;
    let (project, epic, history) = wide_epic(&server).await;
    let pool = &server.fixture.pool;
    // Also reads every page the deletion touches, so the timed attempts start warm.
    assert_one_statement_trigger(pool, &project, &epic).await;
    for _ in 0..3 {
        sqlx::query("CHECKPOINT").execute(pool).await.unwrap();
        let spent = timed_attempt(pool, &project, &epic, WIDEST + 1).await;
        eprintln!("CL-776 deletion attempt, 10,000 events: {spent:?}");
    }
    let started = Instant::now();
    assert_deleted(&server, &project, &epic, &history).await;
    eprintln!("CL-776 epic_delete operation: {:?}", started.elapsed());
    assert_exact_after(pool, &project, &epic, &history).await;
}

/// A 10,000-event Epic (10,001 keys) whose history IDs are also sources in another project
/// and with no project, analyzed, with both layouts equal: (project, Epic, history IDs).
async fn wide_epic(server: &Server) -> (String, String, Vec<String>) {
    let project = server.project.clone();
    let foreign = new_project(server, "Away", "AW").await;
    let (epic, history) = epic_with_history(server, &project, WIDEST).await;
    assert_eq!(history.len(), 10_000, "epic_created and 9,999 edits");
    plant_bystander(server, Some(&foreign), &history[7]).await;
    plant_bystander(server, None, &history[8]).await;
    let pool = &server.fixture.pool;
    sqlx::query(ANALYZE).execute(pool).await.unwrap();
    assert_eq!(count(pool, LAYOUT_DIFF).await, 0, "layouts before");
    let indexed = left(pool, &project, &epic, &history).await;
    assert_eq!(indexed, (10_001, 10_001, 0));
    (project, epic, history)
}

/// No row of the Epic's sources is left in either layout or `epic_unproven_sources`, the same
/// IDs in the other scopes keep their edges, and both layouts are equal.
async fn assert_exact_after(pool: &PgPool, project: &str, epic: &str, history: &[String]) {
    assert_eq!(left(pool, project, epic, history).await, (0, 0, 0));
    let kept_bystanders: (i64, i64) = sqlx::query_as(BYSTANDERS)
        .bind(BYSTANDER)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(kept_bystanders, (2, 2), "other scopes keep the same IDs");
    assert_eq!(count(pool, LAYOUT_DIFF).await, 0, "layouts after");
}

#[tokio::test]
async fn epic_delete_refuses_an_unproven_history_event() {
    let server = Server::start().await;
    let project = server.project.clone();
    let (epic, history) = epic_with_history(&server, &project, 49).await;
    let pool = &server.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.epic_unproven_sources VALUES ('event',$1,$2,'invalid_payload')",
    )
    .bind(&history[3])
    .bind(&project)
    .execute(pool)
    .await
    .unwrap();
    let refused = delete(&server, &project, &epic, 49).await;
    assert_eq!(
        refused["error"]["code"], "EPIC_HISTORY_UNPROVEN",
        "{refused}"
    );
    assert_eq!(kept(&server, &epic).await, (1, 50));
    assert_eq!(left(pool, &project, &epic, &history).await, (51, 51, 1));
    sqlx::query("DELETE FROM checklist.epic_unproven_sources WHERE source_id=$1")
        .bind(&history[3])
        .execute(pool)
        .await
        .unwrap();
    assert_deleted(&server, &project, &epic, &history).await;
    assert_eq!(left(pool, &project, &epic, &history).await, (0, 0, 0));
    assert_eq!(count(pool, LAYOUT_DIFF).await, 0, "layouts after");
}

/// An edge from `source` in another scope, written to both layouts.
async fn plant_bystander(server: &Server, project: Option<&str>, source: &str) {
    let pool = &server.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.epic_incoming_refs(source_project_id,source_kind,source_id,target)
         VALUES($1,'event',$2,$3)",
    )
    .bind(project)
    .bind(source)
    .bind(BYSTANDER)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("SELECT checklist.epic_ref_l3_add_values('event',$2,$1,ARRAY[$3::text])")
        .bind(project)
        .bind(source)
        .bind(BYSTANDER)
        .execute(pool)
        .await
        .unwrap();
}

/// The history deletion fires the statement trigger once and no per-row reference trigger.
async fn assert_one_statement_trigger(pool: &PgPool, project: &str, epic: &str) {
    let mut tx = pool.begin().await.unwrap();
    let explain = "EXPLAIN (ANALYZE, FORMAT JSON)
        DELETE FROM checklist.events WHERE project_id=$1 AND entity_id=$2";
    let plan: Value = sqlx::query_scalar(explain)
        .bind(project)
        .bind(epic)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let triggers: Vec<(&str, i64)> = plan[0]["Triggers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            (
                t["Trigger Name"].as_str().unwrap_or_default(),
                t["Calls"].as_i64().unwrap_or_default(),
            )
        })
        .collect();
    eprintln!("CL-776 history delete triggers: {}", plan[0]["Triggers"]);
    assert!(triggers.contains(&("epic_ref_gone", 1)), "{plan}");
    assert!(
        triggers.iter().all(|(name, _)| *name != "epic_ref_row"),
        "{plan}"
    );
}

/// One attempt of the production deletion, rolled back. It succeeds only when every
/// statement fits the unspent part of the 250 ms budget; nothing retries it here.
async fn timed_attempt(pool: &PgPool, project: &str, epic: &str, revision: i64) -> Duration {
    let mut tx = pool.begin().await.unwrap();
    let fence = "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE";
    let indexed: bool = sqlx::query_scalar(fence).fetch_one(&mut *tx).await.unwrap();
    assert!(indexed, "the reference index is ready");
    let actor = Actor {
        principal: "fixture".into(),
        issuer: "fixture".into(),
        generation: 1,
        key_version: 1,
        proof: None,
        command_id: Uuid::new_v4().to_string(),
    };
    let args = json!({"epic_id": epic, "expected_revision": revision});
    let mut events = Vec::new();
    let started = Instant::now();
    let result = epics::delete(&mut tx, project, &args, &actor, &mut events).await;
    let spent = started.elapsed();
    tx.rollback().await.unwrap();
    assert!(
        !epics::proof_budget_spent(&result),
        "budget spent: {spent:?}"
    );
    assert_eq!(result.expect("one attempt deletes")["deleted"], true);
    spent
}

async fn left(pool: &PgPool, project: &str, epic: &str, history: &[String]) -> (i64, i64, i64) {
    sqlx::query_as(LEFT)
        .bind(project)
        .bind(epic)
        .bind(history)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}
