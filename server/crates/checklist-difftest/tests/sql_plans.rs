//! CL-691 production-shaped PostgreSQL 19 SQL plan build guard.
//!
//! Seeds a disposable PG 19 database matching `server/sql/production-stats.json`,
//! verifies every `checklist` function hash in `server/sql/function_statements.sql`,
//! plans every statement in `server/sql/catalog.json` and `function_statements.sql`,
//! and enforces `server/sql/plan-allowlist.toml` (failing on unallowlisted findings,
//! cost regressions, or stale entries).

#[path = "sql_plans/allowlist.rs"]
mod allowlist;
#[path = "sql_plans/analyze.rs"]
mod analyze;
#[path = "sql_plans/analyze_events.rs"]
mod analyze_events;
#[path = "sql_plans/analyze_uuid.rs"]
mod analyze_uuid;
#[path = "sql_plans/db.rs"]
mod db;
#[path = "sql_plans/plan_retry.rs"]
mod plan_retry;
#[path = "sql_plans/planner.rs"]
mod planner;
#[path = "sql_plans/seed.rs"]
mod seed;
#[path = "sql_plans/seed_sql.rs"]
mod seed_sql;

use std::time::Instant;

use allowlist::{
    AllowEntry, ObservedFinding, evaluate, load_allowlist, parse_allowlist, to_observed,
};
use analyze::{CatalogMeta, analyze_plan};
use db::{apply_planner_settings, repo_root, shared_db};
use plan_retry::explain_statement;
use planner::{
    load_uuid_columns, parse_function_file, plan_all, prepare_temp_tables,
    verify_live_function_hashes,
};
use seed::load_production_stats;

async fn open_planned_conn() -> Option<(std::path::PathBuf, sqlx::PgConnection, serde_json::Value, &'static db::SeededDb)> {
    let root = repo_root();
    let seeded = shared_db().await?;
    let stats = load_production_stats(&root);
    let mut conn = seeded.connect().await;
    apply_planner_settings(&mut conn, &stats["settings"]).await;
    Some((root, conn, stats, seeded))
}

#[tokio::test]
async fn production_shaped_sql_plans_pass_guard() {
    let started = Instant::now();
    let Some((root, mut conn, stats, seeded)) = open_planned_conn().await else {
        return;
    };
    prepare_temp_tables(&mut conn).await;

    let functions = parse_function_file(&root);
    let fn_diffs = verify_live_function_hashes(&mut conn, &functions.prosrc_hashes).await;
    assert!(
        fn_diffs.is_empty(),
        "function_statements.sql drifted from migrated PG 19 schema:\n{}",
        fn_diffs.join("\n")
    );

    let uuid_cols = load_uuid_columns(&mut conn).await;
    let meta = CatalogMeta::from_stats(&stats, uuid_cols);
    let run = plan_all(&mut conn, &root, &meta, &functions).await;
    assert!(
        run.errors.is_empty(),
        "EXPLAIN failures ({}):\n{}",
        run.errors.len(),
        run.errors.join("\n")
    );

    let allow_path = root.join("server/sql/plan-allowlist.toml");
    let entries = load_allowlist(&allow_path).expect("parse server/sql/plan-allowlist.toml");
    let violations = evaluate(&run.findings, &entries);
    eprintln!(
        "sql_plans: planned {} catalog + {} function statements ({} findings, {} allowlisted) in {:.1}s [db={}]",
        run.planned_catalog,
        run.planned_functions,
        run.findings.len(),
        entries.len(),
        started.elapsed().as_secs_f64(),
        seeded.name
    );
    assert!(
        violations.is_empty(),
        "SQL plan guard failed ({} violations, {} findings, {} allowlisted):\n{}",
        violations.len(),
        run.findings.len(),
        entries.len(),
        violations.join("\n")
    );
}

#[tokio::test]
async fn negative_self_test_rejects_bad_plans_and_stale_allowlist() {
    let Some((_root, mut conn, stats, _seeded)) = open_planned_conn().await else {
        return;
    };
    let uuid_cols = load_uuid_columns(&mut conn).await;
    let meta = CatalogMeta::from_stats(&stats, uuid_cols);

    assert_rule_triggered(
        &mut conn,
        &meta,
        "SELECT id FROM checklist.objects WHERE display_name = $1::text",
        "seq_scan_large",
        Some("Seq Scan"),
    )
    .await;
    assert_rule_triggered(
        &mut conn,
        &meta,
        "SELECT seq, occurred_at FROM checklist.events WHERE entity_id = $1::text",
        "unpruned_partitions",
        None,
    )
    .await;
    assert_rule_not_triggered(
        &mut conn,
        &meta,
        "SELECT seq, occurred_at FROM checklist.events WHERE occurred_at >= $1::timestamptz AND occurred_at <= $2::timestamptz AND entity_id = $3::text",
        "unpruned_partitions",
    )
    .await;
    assert_rule_triggered(
        &mut conn,
        &meta,
        "SELECT id FROM checklist.objects WHERE id::text = $1::text",
        "uuid_text_cast",
        Some("Seq Scan"),
    )
    .await;
    assert_rule_triggered(
        &mut conn,
        &meta,
        "SELECT id FROM checklist.storage_holds WHERE project_id = $1::text AND attachment_id = $2::text AND object_id::text = $3::text",
        "uuid_text_cast",
        Some("Index Scan"),
    )
    .await;
    assert_join_uuid_cast_triggers(&mut conn, &meta).await;
    assert_allowlist_enforcement();
}

async fn assert_join_uuid_cast_triggers(conn: &mut sqlx::PgConnection, meta: &CatalogMeta) {
    let hash_sql = "SELECT o.id FROM checklist.objects o JOIN checklist.worker_jobs j ON j.target_id = o.id::text";
    sqlx::raw_sql("SET enable_nestloop = off; SET enable_mergejoin = off;")
        .execute(&mut *conn)
        .await
        .expect("force hash join");
    assert_rule_triggered(conn, meta, hash_sql, "uuid_text_cast", Some("Hash Join")).await;

    sqlx::raw_sql(
        "SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_nestloop = on;",
    )
    .execute(&mut *conn)
    .await
    .expect("force nested loop");
    let nl_sql = "SELECT o.id FROM checklist.projects p LEFT JOIN checklist.objects o ON o.id::text = p.name";
    assert_rule_triggered(conn, meta, nl_sql, "uuid_text_cast", Some("Nested Loop")).await;

    sqlx::raw_sql("SET enable_hashjoin = on; SET enable_mergejoin = on; SET enable_nestloop = on;")
        .execute(&mut *conn)
        .await
        .expect("restore join planner flags");
}

fn plan_has_node_type(node: &serde_json::Value, target: &str) -> bool {
    if node["Node Type"].as_str() == Some(target) {
        return true;
    }
    node["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|child| plan_has_node_type(child, target))
}

async fn assert_rule_triggered(
    conn: &mut sqlx::PgConnection,
    meta: &CatalogMeta,
    sql: &str,
    expected_rule: &str,
    expected_node: Option<&str>,
) {
    let pair = explain_statement(conn, sql)
        .await
        .expect("explain deliberate regression query");
    if let Some(node_type) = expected_node {
        assert!(
            plan_has_node_type(&pair.generic, node_type),
            "expected plan node {node_type} for `{sql}`, got {}",
            pair.generic
        );
    }
    let analyzed = analyze_plan(&pair.generic, meta, true, pair.custom.as_ref());
    let observed = to_observed(
        "self_test",
        "self_test",
        analyzed.worst_cost,
        analyzed.flags,
    );
    let matched = observed.iter().find(|f| f.rule == expected_rule);
    assert!(
        matched.is_some(),
        "expected {expected_rule} for `{sql}`, got {observed:?} (plan={})",
        pair.generic
    );
    if let (Some(node_type), Some(finding)) = (expected_node, matched) {
        assert!(
            finding.detail.starts_with(node_type),
            "expected {expected_rule} on {node_type} for `{sql}`, got `{}` (plan={})",
            finding.detail,
            pair.generic
        );
    }
    assert!(
        !evaluate(&observed, &[]).is_empty(),
        "unallowlisted {expected_rule} must fail guard"
    );
}

async fn assert_rule_not_triggered(
    conn: &mut sqlx::PgConnection,
    meta: &CatalogMeta,
    sql: &str,
    forbidden_rule: &str,
) {
    let pair = explain_statement(conn, sql)
        .await
        .expect("explain pruned control query");
    let analyzed = analyze_plan(&pair.generic, meta, true, pair.custom.as_ref());
    assert!(
        !analyzed.flags.iter().any(|f| f.rule == forbidden_rule),
        "did not expect {forbidden_rule} for `{sql}`, got {:?} (generic={}, custom={:?})",
        analyzed.flags,
        pair.generic,
        pair.custom
    );
}

fn assert_allowlist_enforcement() {
    let stale_entries = parse_allowlist(
        "[[allow]]\nid = \"stale_id\"\nrule = \"seq_scan_large\"\nreason = \"fixed\"\nticket = \"CL-691\"\nmax_worst_cost = 100.0\n",
    )
    .expect("parse stale allowlist");
    let stale_errs = evaluate(&[], &stale_entries);
    assert!(
        stale_errs
            .iter()
            .any(|e| e.contains("stale allowlist entry")),
        "expected stale allowlist failure, got {stale_errs:?}"
    );
    let tight = vec![AllowEntry {
        id: "self_seq".into(),
        rule: "seq_scan_large".into(),
        reason: "budget test".into(),
        ticket: "CL-691".into(),
        max_worst_cost: 1.0,
    }];
    let regressed = vec![ObservedFinding {
        id: "self_seq".into(),
        rule: "seq_scan_large".into(),
        worst_cost: 5000.0,
        detail: "over budget".into(),
        site: "self_test".into(),
    }];
    let cap_errs = evaluate(&regressed, &tight);
    assert!(
        cap_errs.iter().any(|e| e.contains("cost regression")),
        "expected cost regression failure, got {cap_errs:?}"
    );
}
