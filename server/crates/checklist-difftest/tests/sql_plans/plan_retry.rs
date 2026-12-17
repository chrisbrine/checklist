use std::collections::BTreeSet;

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection, Row};

pub(super) struct PlanPair {
    pub(super) generic: Value,
    pub(super) custom: Option<Value>,
}

pub(super) fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let bytes = sql.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        let ch = bytes[idx];
        if ch == b'\'' {
            in_str = !in_str;
            cur.push('\'');
            idx += 1;
            continue;
        }
        if !in_str && ch == b';' {
            push_trimmed(&mut cur, &mut out);
            idx += 1;
            continue;
        }
        let step = sql[idx..].chars().next().map_or(1, char::len_utf8);
        cur.push_str(&sql[idx..idx + step]);
        idx += step;
    }
    push_trimmed(&mut cur, &mut out);
    out
}

fn push_trimmed(cur: &mut String, out: &mut Vec<String>) {
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_owned());
    }
    cur.clear();
}

pub(super) fn is_plannable_part(sql: &str) -> bool {
    let head = sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        head.as_str(),
        "SELECT" | "WITH" | "INSERT" | "UPDATE" | "DELETE" | "VALUES" | "TABLE"
    )
}

pub(super) async fn explain_statement(
    conn: &mut PgConnection,
    sql: &str,
) -> Result<PlanPair, String> {
    let (resolved_sql, generic) = explain_generic_with_retries(conn, sql).await?;
    let custom = explain_custom(conn, &resolved_sql).await;
    Ok(PlanPair { generic, custom })
}

async fn explain_generic_with_retries(
    conn: &mut PgConnection,
    sql: &str,
) -> Result<(String, Value), String> {
    match run_explain_generic(conn, sql).await {
        Ok(plan) => Ok((sql.to_owned(), plan)),
        Err(first_err) => try_cast_retries(conn, sql, first_err).await,
    }
}

async fn try_cast_retries(
    conn: &mut PgConnection,
    sql: &str,
    first_err: String,
) -> Result<(String, Value), String> {
    let mut current_sql = sql.to_owned();
    let mut current_err = first_err.clone();
    let json_params = find_json_params(&current_sql);
    if !json_params.is_empty() {
        let with_json = cast_untyped(&current_sql, "jsonb", Some(&json_params));
        match run_explain_generic(conn, &with_json).await {
            Ok(plan) => return Ok((with_json, plan)),
            Err(err) => {
                current_sql = with_json;
                current_err = err;
            }
        }
    }
    for _ in 0..8 {
        let Some(num) = extract_param_from_error(&current_err) else {
            break;
        };
        match refine_param_type(conn, &current_sql, &num).await {
            RefineStep::Planned(next, plan) => return Ok((next, plan)),
            RefineStep::Progressed(next, err) => {
                current_sql = next;
                current_err = err;
            }
            RefineStep::Stuck => break,
        }
    }
    for typ in ["text", "uuid", "jsonb", "text[]"] {
        let candidate = cast_untyped(&current_sql, typ, None);
        if let Ok(plan) = run_explain_generic(conn, &candidate).await {
            return Ok((candidate, plan));
        }
    }
    Err(first_err)
}

enum RefineStep {
    Planned(String, Value),
    Progressed(String, String),
    Stuck,
}

async fn refine_param_type(conn: &mut PgConnection, sql: &str, num: &str) -> RefineStep {
    let only = BTreeSet::from([num.to_owned()]);
    for typ in [
        "checklist.entity_id",
        "checklist.sha256_digest",
        "text",
        "bytea",
        "uuid",
        "jsonb",
        "bigint",
        "timestamptz",
        "text[]",
    ] {
        let candidate = cast_untyped(sql, typ, Some(&only));
        if candidate == sql {
            continue;
        }
        match run_explain_generic(conn, &candidate).await {
            Ok(plan) => return RefineStep::Planned(candidate, plan),
            Err(err)
                if extract_param_from_error(&err)
                    .as_deref()
                    .is_some_and(|other| other != num) =>
            {
                return RefineStep::Progressed(candidate, err);
            }
            Err(_) => (),
        }
    }
    RefineStep::Stuck
}

async fn run_explain_generic(conn: &mut PgConnection, sql: &str) -> Result<Value, String> {
    let query = format!("EXPLAIN (GENERIC_PLAN, FORMAT JSON) {sql}");
    let row = sqlx::raw_sql(AssertSqlSafe(query))
        .fetch_one(&mut *conn)
        .await
        .map_err(|err| err.to_string())?;
    let val: Value = row.try_get(0).map_err(|err| err.to_string())?;
    extract_plan_root(&val)
}

fn extract_plan_root(val: &Value) -> Result<Value, String> {
    val.as_array()
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("Plan"))
        .cloned()
        .ok_or_else(|| "EXPLAIN JSON missing Plan node".to_owned())
}

fn extract_param_from_error(err: &str) -> Option<String> {
    let (_, rest) = err.split_once("parameter $")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

fn find_json_params(sql: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let bytes = sql.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] != b'$' {
            idx += 1;
            continue;
        }
        let (digits, end) = scan_digits(sql, idx + 1);
        if !digits.is_empty() && sql[end..].trim_start().starts_with("->") {
            out.insert(digits.to_owned());
        }
        idx = end;
    }
    out
}

fn cast_untyped(sql: &str, typ: &str, only: Option<&BTreeSet<String>>) -> String {
    let mut out = String::with_capacity(sql.len() + 32);
    let bytes = sql.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] != b'$' {
            let step = sql[idx..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&sql[idx..idx + step]);
            idx += step;
            continue;
        }
        let (digits, end) = scan_digits(sql, idx + 1);
        let already_typed = sql[end..].trim_start().starts_with("::");
        let selected =
            !digits.is_empty() && !already_typed && only.is_none_or(|set| set.contains(digits));
        out.push('$');
        out.push_str(digits);
        if selected {
            out.push_str("::");
            out.push_str(typ);
        }
        idx = end;
    }
    out
}

fn scan_digits(sql: &str, start: usize) -> (&str, usize) {
    let bytes = sql.as_bytes();
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    (&sql[start..end], end)
}

async fn explain_custom(conn: &mut PgConnection, sql: &str) -> Option<Value> {
    if !sql.contains('$') {
        return None;
    }
    let _ = sqlx::raw_sql("DEALLOCATE ALL").execute(&mut *conn).await;
    let prep = format!("PREPARE _sql_plan_stmt AS {sql}");
    if sqlx::raw_sql(AssertSqlSafe(prep))
        .execute(&mut *conn)
        .await
        .is_err()
    {
        return None;
    }
    let types: Vec<String> = sqlx::query_scalar(
        "SELECT COALESCE(parameter_types::text[], ARRAY[]::text[])
         FROM pg_prepared_statements WHERE name = '_sql_plan_stmt'",
    )
    .fetch_one(&mut *conn)
    .await
    .ok()?;
    let result = run_custom_execute(conn, &types).await;
    let _ = sqlx::raw_sql("DEALLOCATE _sql_plan_stmt")
        .execute(&mut *conn)
        .await;
    result
}

async fn run_custom_execute(conn: &mut PgConnection, types: &[String]) -> Option<Value> {
    if types.is_empty() {
        return None;
    }
    let args: Vec<String> = types.iter().map(|t| sample_literal(t)).collect();
    let _ = sqlx::raw_sql("SET plan_cache_mode = force_custom_plan")
        .execute(&mut *conn)
        .await;
    let exec = format!(
        "EXPLAIN (FORMAT JSON) EXECUTE _sql_plan_stmt({})",
        args.join(", ")
    );
    let val = sqlx::raw_sql(AssertSqlSafe(exec))
        .fetch_one(&mut *conn)
        .await
        .ok()
        .and_then(|row| row.try_get::<Value, _>(0).ok())
        .and_then(|v| extract_plan_root(&v).ok());
    let _ = sqlx::raw_sql("SET plan_cache_mode = auto")
        .execute(&mut *conn)
        .await;
    val
}

const SAMPLE_LITERALS: &[(&str, &str)] = &[
    ("uuid", "'00000000-0000-4000-8000-000000000001'::uuid"),
    (
        "uuid[]",
        "ARRAY['00000000-0000-4000-8000-000000000001'::uuid]",
    ),
    ("boolean", "true"),
    (
        "timestamp with time zone",
        "'2026-12-10 00:00:00+00'::timestamptz",
    ),
    ("date", "'2026-12-10'::date"),
    ("interval", "'1 day'::interval"),
    ("jsonb", "'{}'::jsonb"),
    ("checklist.small_json", "'{}'::jsonb"),
    ("bytea", "decode(repeat('01', 32), 'hex')::bytea"),
    (
        "checklist.sha256_digest",
        "decode(repeat('01', 32), 'hex')::bytea",
    ),
    ("text[]", "ARRAY['p1']::text[]"),
    ("checklist.entity_id[]", "ARRAY['p1']::text[]"),
];

const NUMERIC_TYPES: &[&str] = &[
    "smallint",
    "integer",
    "bigint",
    "checklist.revision_number",
    "checklist.byte_count",
    "numeric",
    "double precision",
    "real",
];

fn sample_literal(pg_type: &str) -> String {
    if let Some((_, lit)) = SAMPLE_LITERALS.iter().find(|(t, _)| *t == pg_type) {
        return (*lit).to_owned();
    }
    if NUMERIC_TYPES.contains(&pg_type) {
        return format!("1::{pg_type}");
    }
    if matches!(pg_type, "bigint[]" | "integer[]") {
        return format!("ARRAY[1]::{pg_type}");
    }
    if pg_type.ends_with("[]") {
        return format!("ARRAY[]::{pg_type}");
    }
    "'p1'::text".into()
}
