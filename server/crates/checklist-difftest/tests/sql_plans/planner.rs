use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};

use super::allowlist::{ObservedFinding, to_observed};
use super::analyze::{CatalogMeta, analyze_plan};
use super::plan_retry::{explain_statement, is_plannable_part, split_sql_statements};

pub(super) struct PlanRun {
    pub(super) planned_catalog: usize,
    pub(super) planned_functions: usize,
    pub(super) errors: Vec<String>,
    pub(super) findings: Vec<ObservedFinding>,
}

pub(super) struct FunctionFile {
    pub(super) prosrc_hashes: BTreeMap<String, String>,
    pub(super) statements: Vec<(String, String)>,
}

pub(super) async fn prepare_temp_tables(conn: &mut PgConnection) {
    for ddl in [
        "CREATE TEMP TABLE IF NOT EXISTS move_membership_exits (interval text PRIMARY KEY, d jsonb NOT NULL)",
        "CREATE TEMP TABLE IF NOT EXISTS move_receipt_names (id uuid PRIMARY KEY, name text COLLATE \"C\" NOT NULL)",
        "CREATE TEMP TABLE IF NOT EXISTS move_generations (session text COLLATE \"C\", source text COLLATE \"C\", mapped bigint)",
    ] {
        sqlx::query(AssertSqlSafe(ddl))
            .execute(&mut *conn)
            .await
            .expect("create pg_temp helper table");
    }
}

pub(super) async fn load_uuid_columns(conn: &mut PgConnection) -> BTreeSet<(String, String)> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname, a.attname
         FROM pg_attribute a
         JOIN pg_class c ON c.oid = a.attrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_type t ON t.oid = a.atttypid
         WHERE n.nspname = 'checklist' AND a.attnum > 0 AND NOT a.attisdropped
           AND t.typname = 'uuid'",
    )
    .fetch_all(&mut *conn)
    .await
    .expect("query uuid columns");
    rows.into_iter().collect()
}

pub(super) fn parse_function_file(root: &Path) -> FunctionFile {
    let path = root.join("server/sql/function_statements.sql");
    let text = fs::read_to_string(&path).expect("read server/sql/function_statements.sql");
    let mut prosrc_hashes = BTreeMap::new();
    let mut statements = Vec::new();
    let mut current_fn: Option<String> = None;
    let mut pending_stmt: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix("-- @function:") {
            current_fn = Some(name.trim().to_owned());
        } else if let Some(hash) = line.strip_prefix("-- @prosrc_hash:")
            && let Some(name) = &current_fn
        {
            prosrc_hashes.insert(name.clone(), hash.trim().to_owned());
        } else if let Some(label) = line.strip_prefix("-- @stmt:") {
            pending_stmt = Some(label.trim().to_owned());
        } else if !line.starts_with("--")
            && let Some(label) = pending_stmt.take()
        {
            statements.push((label, line.trim_end_matches(';').to_owned()));
        }
    }
    FunctionFile {
        prosrc_hashes,
        statements,
    }
}

pub(super) async fn verify_live_function_hashes(
    conn: &mut PgConnection,
    recorded: &BTreeMap<String, String>,
) -> Vec<String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT p.proname || '/' || p.pronargs,
                left(encode(sha256(convert_to(pg_get_functiondef(p.oid), 'UTF8')), 'hex'), 16)
         FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace
         JOIN pg_language l ON l.oid = p.prolang
         WHERE n.nspname = 'checklist' AND l.lanname IN ('sql', 'plpgsql')
         ORDER BY p.proname, p.pronargs",
    )
    .fetch_all(&mut *conn)
    .await
    .expect("query live pg_proc hashes");
    let live: BTreeMap<String, String> = rows.into_iter().collect();
    let mut diffs = Vec::new();
    for (name, hash) in &live {
        if recorded.get(name) != Some(hash) {
            diffs.push(format!(
                "function prosrc drift: {name} live={hash} recorded={:?}",
                recorded.get(name)
            ));
        }
    }
    for name in recorded.keys() {
        if !live.contains_key(name) {
            diffs.push(format!(
                "stale function entry in function_statements.sql: {name}"
            ));
        }
    }
    diffs
}

pub(super) async fn plan_all(
    conn: &mut PgConnection,
    root: &Path,
    meta: &CatalogMeta,
    functions: &FunctionFile,
) -> PlanRun {
    let cat_text = fs::read_to_string(root.join("server/sql/catalog.json"))
        .expect("read server/sql/catalog.json");
    let catalog: Value = serde_json::from_str(&cat_text).expect("parse catalog.json");
    let mut run = PlanRun {
        planned_catalog: 0,
        planned_functions: 0,
        errors: Vec::new(),
        findings: Vec::new(),
    };
    if let Some(stmts) = catalog["statements"].as_array() {
        for stmt in stmts {
            plan_catalog_entry(conn, meta, stmt, &mut run).await;
        }
    }
    for (label, sql) in &functions.statements {
        let id = format!("FN.{label}");
        plan_single_sql(
            conn,
            meta,
            (&id, "server/sql/function_statements.sql", sql),
            &mut run,
        )
        .await;
        run.planned_functions += 1;
    }
    run
}

async fn plan_catalog_entry(
    conn: &mut PgConnection,
    meta: &CatalogMeta,
    stmt: &Value,
    run: &mut PlanRun,
) {
    if stmt["utility"].as_bool().unwrap_or(false) {
        return;
    }
    let (Some(id), Some(sql)) = (stmt["id"].as_str(), stmt["sql"].as_str()) else {
        return;
    };
    let site = first_site(stmt);
    let parts: Vec<String> = split_sql_statements(sql)
        .into_iter()
        .filter(|part| is_plannable_part(part))
        .collect();
    if parts.is_empty() {
        return;
    }
    for (idx, part) in parts.iter().enumerate() {
        let key = if parts.len() == 1 {
            id.to_owned()
        } else {
            format!("{id}.{idx}")
        };
        plan_single_sql(conn, meta, (&key, &site, part), run).await;
    }
    run.planned_catalog += 1;
}

fn first_site(stmt: &Value) -> String {
    stmt["sites"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|s| s["file"].as_str())
        .unwrap_or("unknown")
        .to_owned()
}

async fn plan_single_sql(
    conn: &mut PgConnection,
    meta: &CatalogMeta,
    item: (&str, &str, &str),
    run: &mut PlanRun,
) {
    let (id, site, sql) = item;
    let pair = match explain_statement(conn, sql).await {
        Ok(pair) => pair,
        Err(err) => {
            run.errors
                .push(format!("EXPLAIN failed for {id} ({site}): {err}"));
            return;
        }
    };
    let generic = analyze_plan(&pair.generic, meta, true, pair.custom.as_ref());
    let mut flags = generic.flags;
    let mut worst = generic.worst_cost;
    if let Some(custom_plan) = &pair.custom {
        let custom = analyze_plan(custom_plan, meta, false, None);
        worst = worst.max(custom.worst_cost);
        flags.extend(custom.flags);
    }
    run.findings.extend(to_observed(id, site, worst, flags));
}
