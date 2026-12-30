//! CL-768: the Epic deletion reference proof probes every key through the target index. An
//! Epic with thousands of history events (far above the ~568 keys at which one wide
//! `target = ANY(...)` planned a sequential scan) is still decided exactly: only edges from
//! the Epic record and its own history events in its own project are allowed.
use super::{Server, id, send};
use checklist_store_admission::queues::WorkerLane;
use checklist_store_runtime::base::fixture::run_project_operation;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The production proof statement, run here as `proven_references` runs it.
const PROOF: &str = include_str!("../../../checklist-store-projects/src/epics/delete_proof.sql");
/// History events beyond `epic_created`, so each refused Epic proves `HISTORY + 2` keys.
const HISTORY: i64 = 2_999;
/// A history whose events the deletion also removes inside its budget (601 keys).
const DELETED: i64 = 599;
/// The widest history a deletion proves: 10,000 events, 10,001 keys.
pub(super) const WIDEST: i64 = 9_999;
/// Sorts after every UUID in `epic_incoming_target_idx`, so the probe must pass every own edge.
const LAST: &str = "zzzz-not-history";

/// One edge planted behind the trigger, as (source project, kind, source ID, target).
#[derive(Clone, Copy)]
enum Source {
    /// A source ID of this Epic's own history, but in another project.
    ForeignProjectHistory,
    /// The Epic's own record ID with no project.
    ProjectlessEpicRecord,
    /// Another record in the same project.
    SameProjectRecord,
    /// An event outside the history, last in index order on the Epic key.
    StrangerEvent,
}

#[checklist_test_pg::pg_test]
async fn epic_delete_proves_thousands_of_keys_exactly() {
    let server = Server::start().await;
    let project = server.project.clone();
    let foreign = new_project(&server, "Away", "AW").await;
    for source in [
        Source::ForeignProjectHistory,
        Source::ProjectlessEpicRecord,
        Source::SameProjectRecord,
        Source::StrangerEvent,
    ] {
        refuses_planted_edge(&server, (&project, &foreign), source).await;
    }
    let (epic, _) = epic_with_history(&server, &project, HISTORY).await;
    let unproven = "INSERT INTO checklist.epic_unproven_sources
        VALUES ('record','fixture-unproven',$1,'invalid_payload')";
    execute(&server, unproven, &foreign).await;
    let refused = delete(&server, &project, &epic, HISTORY).await;
    let code = &refused["error"]["code"];
    assert_eq!(code, "EPIC_HISTORY_UNPROVEN", "{refused}");
    let proven = "DELETE FROM checklist.epic_unproven_sources WHERE source_project_id=$1";
    execute(&server, proven, &foreign).await;
    let (epic, history) = epic_with_history(&server, &project, DELETED).await;
    assert_deleted(&server, &project, &epic, &history).await;
}

/// A fresh wide Epic with one planted foreign edge is refused and kept whole.
async fn refuses_planted_edge(server: &Server, (project, foreign): (&str, &str), source: Source) {
    let (epic, history) = epic_with_history(server, project, HISTORY).await;
    let middle = history[history.len() / 2].as_str();
    let (source, target) = match source {
        Source::ForeignProjectHistory => ((Some(foreign), "event", history[7].as_str()), middle),
        Source::ProjectlessEpicRecord => ((None, "record", epic.as_str()), epic.as_str()),
        Source::SameProjectRecord => ((Some(project), "record", "fixture-record"), middle),
        Source::StrangerEvent => ((Some(project), "event", LAST), epic.as_str()),
    };
    plant(server, source, target).await;
    let refused = delete(server, project, &epic, HISTORY).await;
    assert_eq!(refused["error"]["code"], "EPIC_REFERENCED", "{refused}");
    assert_eq!(kept(server, &epic).await, (1, HISTORY + 1));
}

#[checklist_test_pg::pg_test]
async fn epic_delete_proof_of_ten_thousand_keys_fits_the_budget() {
    let server = Server::start().await;
    let project = server.project.clone();
    let (epic, history) = epic_with_history(&server, &project, WIDEST).await;
    assert_eq!(history.len() + 1, 10_001, "the Epic and 10,000 events");
    let pool = &server.fixture.pool;
    let analyze = sqlx::query(
        "VACUUM (ANALYZE) checklist.epic_ref_targets, checklist.epic_ref_sources,
         checklist.epic_ref_edges, checklist.epic_ref_shapes, checklist.epic_ref_shape_keys",
    );
    analyze.execute(pool).await.unwrap();
    let mut keys = history.clone();
    keys.push(epic.clone());
    let proof = (
        project.as_str(),
        epic.as_str(),
        keys.as_slice(),
        history.as_slice(),
    );
    for generic in [false, true] {
        assert_probes_per_key(&server, proof, generic).await;
    }
    for _ in 0..3 {
        assert_eq!(timed_proof(&server, proof).await, (false, false));
    }
    plant(&server, (Some(&project), "event", LAST), &epic).await;
    assert_eq!(timed_proof(&server, proof).await, (false, true));
}

type Proof<'a> = (&'a str, &'a str, &'a [String], &'a [String]);

/// Runs the proof under the 250 ms statement timeout the deletion gives it.
async fn timed_proof(server: &Server, (p, epic, keys, history): Proof<'_>) -> (bool, bool) {
    let mut tx = server.fixture.pool.begin().await.unwrap();
    let budget = sqlx::query("SET LOCAL statement_timeout='250ms'");
    budget.execute(&mut *tx).await.unwrap();
    let started = Instant::now();
    let decided = sqlx::query_as(PROOF)
        .bind(p)
        .bind(epic)
        .bind(keys)
        .bind(history)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let spent = started.elapsed();
    eprintln!("proof of {} keys: {spent:?}", keys.len());
    assert!(spent < Duration::from_millis(250), "{spent:?}");
    decided
}

/// Both the custom plan (keys bound) and the generic plan probe the target index once per key.
async fn assert_probes_per_key(server: &Server, proof: Proof<'_>, generic: bool) {
    let (p, epic, keys, history) = proof;
    let pool = &server.fixture.pool;
    let plan: Value = if generic {
        // The simple protocol takes `$n` unbound, as GENERIC_PLAN plans it.
        let explain = format!("EXPLAIN (GENERIC_PLAN, FORMAT JSON) {PROOF}");
        let row = sqlx::raw_sql(sqlx::AssertSqlSafe(explain))
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::Row::get(&row, 0)
    } else {
        let explain = sqlx::AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {PROOF}"));
        let query = sqlx::query_scalar(explain)
            .bind(p)
            .bind(epic)
            .bind(keys)
            .bind(history);
        query.fetch_one(pool).await.unwrap()
    };
    let mut scans = Vec::new();
    collect_scans(&plan[0]["Plan"], &mut scans);
    let l3_tables = ["epic_ref_targets", "epic_ref_edges", "epic_ref_sources"];
    let refs: Vec<_> = scans
        .iter()
        .filter(|(_, rel, _)| l3_tables.contains(&rel.as_str()))
        .collect();
    assert!(
        scans
            .iter()
            .any(|(_, rel, idx)| rel == "epic_ref_targets" && idx == "epic_ref_targets_target_key"),
        "generic={generic}: {plan}"
    );
    assert!(
        scans
            .iter()
            .any(|(_, _, idx)| idx == "epic_ref_edges_target_idx"),
        "generic={generic}: {plan}"
    );
    assert!(
        refs.iter().all(|(node, _, _)| node != "Seq Scan"),
        "generic={generic}: {plan}"
    );
}

fn collect_scans(node: &Value, out: &mut Vec<(String, String, String)>) {
    if node["Relation Name"].is_string() || node["Index Name"].is_string() {
        let text = |key: &str| node[key].as_str().unwrap_or_default().to_owned();
        out.push((text("Node Type"), text("Relation Name"), text("Index Name")));
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        collect_scans(child, out);
    }
}

/// The deletion succeeds inside its budget, removes the Epic and its history and retires
/// every proven key.
pub(super) async fn assert_deleted(server: &Server, project: &str, epic: &str, history: &[String]) {
    let deleted = delete(server, project, epic, history.len() as i64 - 1).await;
    assert_eq!(deleted["data"]["deleted"], true, "{deleted}");
    assert_eq!(
        kept(server, epic).await,
        (0, 0),
        "the Epic and its history are gone"
    );
    let mut keys = history.to_vec();
    keys.push(epic.to_owned());
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.retired_epic_targets WHERE target=ANY($1::text[])",
    )
    .bind(&keys)
    .fetch_one(&server.fixture.pool)
    .await
    .unwrap();
    assert_eq!(retired, keys.len() as i64, "every proven key is retired");
}

pub(super) async fn new_project(server: &Server, name: &str, prefix: &str) -> String {
    let args = json!({"name":name,"key_prefix":prefix});
    id(&server.owner("project_create", args).await).to_owned()
}

/// An Epic whose revision equals its `epic_created` event plus `extra` `group_edited`
/// events, as the proof requires; returns its ID and every history event ID.
pub(super) async fn epic_with_history(
    server: &Server,
    project: &str,
    extra: i64,
) -> (String, Vec<String>) {
    let epic = id(&server.epic("Wide").await).to_owned();
    let pool = &server.fixture.pool;
    sqlx::query(
        "WITH clock AS (
           UPDATE checklist.installation SET event_head=event_head+$3
           RETURNING event_head-$3 AS base, clock_timestamp() AS at
         ), journal AS (
           INSERT INTO checklist.event_ids(id,seq,occurred_at)
           SELECT gen_random_uuid()::text, base+n, at FROM clock, generate_series(1,$3) n
           RETURNING id,seq,occurred_at
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,$2,'fixture','group_edited','project','{}' FROM journal",
    )
    .bind(project)
    .bind(&epic)
    .bind(extra)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.epics SET revision=$3 WHERE project_id=$1 AND id=$2")
        .bind(project)
        .bind(&epic)
        .bind(extra + 1)
        .execute(pool)
        .await
        .unwrap();
    let history = sqlx::query_scalar(
        "SELECT id::text FROM checklist.events WHERE project_id=$1 AND entity_id=$2 ORDER BY seq",
    )
    .bind(project)
    .bind(&epic)
    .fetch_all(pool)
    .await
    .unwrap();
    (epic, history)
}

async fn plant(server: &Server, source: (Option<&str>, &str, &str), target: &str) {
    sqlx::query("SELECT checklist.epic_ref_l3_add_values($2,$3,$1,ARRAY[$4::text])")
        .bind(source.0)
        .bind(source.1)
        .bind(source.2)
        .bind(target)
        .execute(&server.fixture.pool)
        .await
        .unwrap();
}

async fn execute(server: &Server, sql: &'static str, project: &str) {
    sqlx::query(sql)
        .bind(project)
        .execute(&server.fixture.pool)
        .await
        .unwrap();
}

/// Deletes through the project route: the command is accepted as an operation, which this
/// test runs on its own worker lease, then reads the terminal operation.
pub(super) async fn delete(server: &Server, project: &str, epic: &str, extra: i64) -> Value {
    assert_eq!(
        project, server.project,
        "the harness signs for its own project"
    );
    let args = json!({"epic_id":epic,"expected_revision":extra + 1});
    let accepted = server.project_response("epic_delete", &args).await;
    assert_eq!(accepted["command_outcome"], "accepted", "{accepted}");
    let operation = accepted["operation_id"].as_str().unwrap();
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let leases = server.fixture.store.claim_jobs(&lane, 1).await.unwrap();
    assert_eq!(leases[0].target_id, operation);
    run_project_operation(&server.fixture.service, &leases[0])
        .await
        .unwrap();
    let url = format!("{}/v1/operations/{operation}", server.projects);
    send(
        server
            .client
            .get(url)
            .bearer_auth(&server.fixture.owner.access_token),
    )
    .await
}

pub(super) async fn kept(server: &Server, epic: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.epics WHERE id=$1),
                (SELECT count(*) FROM checklist.events WHERE entity_id=$1)",
    )
    .bind(epic)
    .fetch_one(&server.fixture.pool)
    .await
    .unwrap()
}
