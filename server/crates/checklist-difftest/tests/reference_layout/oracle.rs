//! CL-712 / CL-769 / CL-1017 oracle: verifies the production L3 layout (`l3_live`)
//! against the independent flat shadow oracle (`l0_current`), using process-wide
//! PostgreSQL `TEMPLATE` databases so each test clones an already-migrated oracle store.
use crate::identity_fixture::{disposable_endpoint, disposable_pool};
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    collections::HashMap,
    future::Future,
    process,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

const CURRENT: &str = "l0_current";
/// The production L3 tables behind the same interface.
const LIVE: &str = "l3_live";
const COMPARED: [&str; 1] = [LIVE];

type TemplateSlot = (OnceCell<String>, AsyncMutex<()>);

/// Per-source proof rows in the form of `move_verify/epic_references.py`
/// REFERENCE_PROOFS: kind, source, project, count, sha256 of sorted hex targets.
const PROOFS: &str = r#"SELECT json_build_array(source_kind, source_id, source_project_id, count(*),
    encode(sha256(convert_to(string_agg(encode(convert_to(target, 'UTF8'), 'hex'), ','
        ORDER BY target COLLATE "C"), 'UTF8')), 'hex'))::text
FROM @schema@.all_edges GROUP BY source_project_id, source_kind, source_id
ORDER BY source_project_id COLLATE "C", source_kind COLLATE "C", source_id COLLATE "C""#;

const REFS_FROM_DIFF: &str = r#"WITH src AS (
    SELECT source_project_id p, source_kind k, source_id s FROM l0_current.all_edges
    UNION SELECT source_project_id, source_kind, source_id FROM @schema@.all_edges)
SELECT count(*) FROM src
WHERE ARRAY(SELECT x FROM l0_current.refs_from(k, s, p) x ORDER BY x COLLATE "C")
      IS DISTINCT FROM ARRAY(SELECT x FROM @schema@.refs_from(k, s, p) x ORDER BY x COLLATE "C")"#;

const EDGE_DIFF: &str = r#"SELECT count(*) FROM (
    (SELECT * FROM l0_current.all_edges EXCEPT ALL SELECT * FROM @schema@.all_edges)
    UNION ALL
    (SELECT * FROM @schema@.all_edges EXCEPT ALL SELECT * FROM l0_current.all_edges)) d"#;

const DECISION_DIFF: &str = r#"SELECT count(*) FROM (
    (SELECT consumer, probe, result FROM refproto.decisions WHERE layout = 'l0_current'
     EXCEPT ALL SELECT consumer, probe, result FROM refproto.decisions WHERE layout = '@schema@')
    UNION ALL
    (SELECT consumer, probe, result FROM refproto.decisions WHERE layout = '@schema@'
     EXCEPT ALL SELECT consumer, probe, result FROM refproto.decisions WHERE layout = 'l0_current')) d"#;

const UNPROVEN_DIFF: &str = r#"SELECT count(*) FROM (
    (SELECT source_kind::text, source_id::text, source_project_id::text, reason::text FROM checklist.epic_unproven_sources
     EXCEPT ALL SELECT source_kind::text, source_id::text, source_project_id::text, reason::text FROM refproto.unproven_sources)
    UNION ALL
    (SELECT source_kind::text, source_id::text, source_project_id::text, reason::text FROM refproto.unproven_sources
     EXCEPT ALL SELECT source_kind::text, source_id::text, source_project_id::text, reason::text FROM checklist.epic_unproven_sources)) d"#;

/// Every distinct target (current edges, retired targets, every L3 dictionary
/// string including orphans, one absent string) in every project scope, plus
/// each source's whole target set as one multi-key probe.
const PROBES: &str = r#"ANALYZE l0_current.refs;
TRUNCATE refproto.probes RESTART IDENTITY;
DELETE FROM refproto.decisions;
INSERT INTO refproto.probes (project, keys)
SELECT p.id, ARRAY[t.target] FROM (
    SELECT target FROM l0_current.all_edges
    UNION SELECT target::text FROM checklist.retired_epic_targets
    UNION SELECT target::text FROM checklist.epic_ref_targets UNION SELECT 'absent-target') t
CROSS JOIN (SELECT id::text FROM checklist.projects UNION ALL SELECT NULL) p;
INSERT INTO refproto.probes (project, keys)
SELECT source_project_id, array_agg(target ORDER BY target COLLATE "C")
FROM l0_current.all_edges GROUP BY source_project_id, source_kind, source_id;"#;

const COVERAGE: &str = r#"SELECT (SELECT count(*) FROM l3_live.all_edges),
    (SELECT count(*) FROM checklist.epic_ref_sources),
    (SELECT count(*) FROM checklist.epic_unproven_sources),
    (SELECT count(*) FROM refproto.probes),
    (SELECT count(*) FROM refproto.decisions
     WHERE layout = 'l0_current' AND result IS NOT NULL AND result <> 'false/false')"#;

/// Counts behind one oracle comparison, printed so a run shows it was not vacuous.
#[derive(Debug)]
pub(crate) struct Coverage {
    pub(crate) edges: i64,
    pub(crate) sources: i64,
    pub(crate) unproven: i64,
    pub(crate) probes: i64,
    pub(crate) blocking_decisions: i64,
}

pub(crate) async fn open() -> PgPool {
    open_from_template("base", |_| async {}).await
}

pub(crate) async fn open_from_template<F, Fut>(kind: &str, seed: F) -> PgPool
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = ()>,
{
    let endpoint = disposable_endpoint();
    let db = clone_oracle_template(&endpoint, kind, seed).await;
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.database(&db))
        .await
        .expect("connect cloned reference-layout db")
}

async fn clone_oracle_template<F, Fut>(ep: &PgConnectOptions, kind: &str, seed: F) -> String
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = ()>,
{
    static TPLS: OnceLock<Mutex<HashMap<String, Arc<TemplateSlot>>>> = OnceLock::new();
    let key = format!(
        "{kind}:{}:{}:{}:{}",
        ep.get_host(),
        ep.get_port(),
        ep.get_username(),
        ep.get_database().unwrap_or_default()
    );
    let slot = TPLS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Arc::new((OnceCell::new(), AsyncMutex::new(()))))
        .clone();
    let tpl = slot
        .0
        .get_or_init(|| async { build_oracle_template(ep, kind, seed).await })
        .await;
    let _guard = slot.1.lock().await;
    checklist_test_pg::clone_from_template(ep, tpl, &format!("reflayout_{kind}")).await
}

async fn build_oracle_template<F, Fut>(ep: &PgConnectOptions, kind: &str, seed: F) -> String
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = ()>,
{
    let tpl = checklist_test_pg::clone_migrated_database(
        ep,
        &format!("reflayout_tpl_{kind}_{}", process::id()),
    )
    .await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(ep.clone().database(&tpl))
        .await
        .expect("connect oracle template");
    install(&pool).await;
    seed(pool.clone()).await;
    pool.close().await;
    let mut c = PgConnection::connect_with(ep).await.unwrap();
    checklist_test_pg::wait_for_zero_sessions(&mut c, &tpl).await;
    let _ = c.close().await;
    tpl
}

pub(crate) async fn open_at(version: i64) -> PgPool {
    let pool = disposable_pool("reference-layout-at").await;
    let mut conn = pool.acquire().await.expect("acquire");
    checklist_store_migrations::migrator()
        .run_direct(Some(version), &mut *conn, false)
        .await
        .expect("migrate through version");
    pool
}

pub(crate) async fn refresh_probes(pool: &PgPool) {
    exec(pool, PROBES).await;
}

async fn install(pool: &PgPool) {
    for body in [
        include_str!("l0_current.sql"),
        include_str!("shadow.sql"),
        include_str!("shadow_trigger.sql"),
        include_str!("random_docs.sql"),
        include_str!("l3_live.sql"),
    ] {
        exec(pool, body).await;
    }
    install_decisions(pool, CURRENT, "refproto.unproven_sources").await;
    install_decisions(pool, LIVE, "checklist.epic_unproven_sources").await;
}

async fn install_decisions(pool: &PgPool, schema: &str, unproven: &str) {
    let sql = include_str!("decisions.sql")
        .replace("@schema@", schema)
        .replace("@unproven@", unproven);
    exec(pool, &sql).await;
}

pub(crate) async fn exec(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("SQL failed: {err}\n{sql}"));
}

pub(crate) async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|err| panic!("SQL failed: {err}\n{sql}"))
}

async fn proofs(pool: &PgPool, schema: &str) -> Vec<String> {
    let sql = PROOFS.replace("@schema@", schema);
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .expect("reference proofs")
}

async fn record_decisions(pool: &PgPool, schema: &str) {
    let sql = format!(
        "INSERT INTO refproto.decisions SELECT '{schema}', * FROM {schema}.decision_rows()"
    );
    exec(pool, &sql).await;
}

/// Compare production L3 (`l3_live`) with the flat shadow oracle: complete edge sets,
/// per-source proof digests, both lookup directions, unproven sources and consumer decisions.
pub(crate) async fn assert_layouts_match(pool: &PgPool, step: &str) -> Coverage {
    exec(pool, PROBES).await;
    record_decisions(pool, CURRENT).await;
    let oracle_proofs = proofs(pool, CURRENT).await;
    assert_eq!(
        count(pool, UNPROVEN_DIFF).await,
        0,
        "unproven sources differ at {step}"
    );
    for layout in COMPARED {
        assert_layout_matches(pool, layout, step, &oracle_proofs).await;
    }
    let coverage = coverage(pool).await;
    println!(
        "CL-712 oracle step={step} layouts={} {coverage:?}",
        COMPARED.len()
    );
    coverage
}

/// Edge rows in which `checklist.epic_incoming_refs` (rebuilt L0) and `l3_live` differ.
pub(crate) async fn rebuilt_l0_diff(pool: &PgPool) -> i64 {
    count(
        pool,
        r#"WITH l0 AS (
               SELECT source_project_id::text, source_kind::text, source_id::text, target::text
               FROM checklist.epic_incoming_refs
           )
           SELECT count(*) FROM (
               (SELECT * FROM l0 EXCEPT ALL SELECT * FROM l3_live.all_edges)
               UNION ALL
               (SELECT * FROM l3_live.all_edges EXCEPT ALL SELECT * FROM l0)
           ) d"#,
    )
    .await
}

async fn assert_layout_matches(pool: &PgPool, layout: &str, step: &str, oracle_proofs: &[String]) {
    record_decisions(pool, layout).await;
    let edges = count(pool, &EDGE_DIFF.replace("@schema@", layout)).await;
    assert_eq!(edges, 0, "{layout} edge set differs at {step}");
    let layout_proofs = proofs(pool, layout).await;
    assert_eq!(
        layout_proofs, oracle_proofs,
        "{layout} proofs differ at {step}"
    );
    let from = count(pool, &REFS_FROM_DIFF.replace("@schema@", layout)).await;
    assert_eq!(from, 0, "{layout} source->target lookups differ at {step}");
    let decided = count(pool, &DECISION_DIFF.replace("@schema@", layout)).await;
    assert_eq!(decided, 0, "{layout} deletion decisions differ at {step}");
}

async fn coverage(pool: &PgPool) -> Coverage {
    let (edges, sources, unproven, probes, blocking_decisions): (i64, i64, i64, i64, i64) =
        sqlx::query_as(COVERAGE)
            .fetch_one(pool)
            .await
            .expect("oracle coverage");
    Coverage {
        edges,
        sources,
        unproven,
        probes,
        blocking_decisions,
    }
}

/// Negative control: one production L3 edge dropped behind the trigger's back must
/// show in the edge set, the proof digests and at least one deletion decision.
pub(crate) async fn assert_detects_lost_edge(pool: &PgPool) {
    exec(
        pool,
        "DELETE FROM checklist.epic_ref_edges WHERE (source, target) IN (
             SELECT e.source, e.target FROM checklist.epic_ref_edges e
             JOIN checklist.epic_ref_targets t ON t.id = e.target WHERE t.target = 'e-1' LIMIT 1)",
    )
    .await;
    exec(pool, PROBES).await;
    record_decisions(pool, CURRENT).await;
    record_decisions(pool, LIVE).await;
    let edges = count(pool, &EDGE_DIFF.replace("@schema@", LIVE)).await;
    let decided = count(pool, &DECISION_DIFF.replace("@schema@", LIVE)).await;
    let digests_differ = proofs(pool, CURRENT).await != proofs(pool, LIVE).await;
    println!(
        "CL-712 negative control: edge_diff={edges} decision_diff={decided} digests_differ={digests_differ}"
    );
    assert!(
        edges == 1 && decided > 0 && digests_differ,
        "the oracle missed a lost edge"
    );
}

/// A write that must fail with `code` in the production trigger (and so for
/// every layout, which runs in the same statement).
pub(crate) async fn assert_rejected(pool: &PgPool, sql: &str, code: &str) {
    let err = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .expect_err(sql);
    let got = err.as_database_error().and_then(|db| db.code());
    assert_eq!(got.as_deref(), Some(code), "{sql}: {err}");
}

/// While any source is unproven, both oracle and production L3 keep every deletion blocked:
/// Epic deletion refuses, and the purge and media proofs name the source.
pub(crate) async fn assert_unproven_blocks(pool: &PgPool, event: &str, record: &str) {
    for schema in std::iter::once(CURRENT).chain(COMPARED) {
        let sql = format!(
            "SELECT (SELECT unproven FROM {schema}.epic_delete_blocked('proj-a', 'e-1', '{{}}'))::int
              + (SELECT count(*) FROM {schema}.history_candidates('proj-a', ARRAY['absent-target']) c
                 WHERE c = '{event}')::int
              + (SELECT count(*) FROM {schema}.media_unknown_sources('proj-a', ARRAY['absent-target']) c
                 WHERE c = 'proj-a|' || checklist.epic_reference_source_id(
                     'workflow_records', 'record', jsonb_build_object('id', '{record}')))::int"
        );
        let blocked: i32 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .expect("unproven decisions");
        assert_eq!(blocked, 3, "{schema} must keep unproven sources blocking");
    }
}
