use std::fs;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::index::{Program, ScopeFrame};
use crate::{Catalog, SourceFile, audit, extract, write_catalog};

fn sources<'a>(entries: &'a [(&'a str, &'a str)]) -> Vec<SourceFile<'a>> {
    entries
        .iter()
        .map(|(path, text)| SourceFile {
            path,
            text,
            test_only: false,
        })
        .collect()
}

fn sqls(catalog: &Catalog) -> Vec<&str> {
    catalog.statements.iter().map(|s| s.sql.as_str()).collect()
}

#[test]
fn call_sites_share_syntax_and_keep_individual_positions() {
    let calls = "sqlx::query(q);".repeat(64);
    let source = format!("fn run() {{ let q = \"SELECT 1\"; {calls} }}");
    let entries = [("server/crates/demo/src/lib.rs", source.as_str())];
    let program = Program::build(&sources(&entries));
    let def = &program.fns["run"][0].1;
    let calls = &program.calls["query"];
    assert_eq!(calls.len(), 64);
    assert_eq!(program.sites.len(), calls.len());
    for (index, (call, site)) in calls.iter().zip(&program.sites).enumerate() {
        assert!(Rc::ptr_eq(call.fn_def.as_ref().unwrap(), def));
        assert!(Rc::ptr_eq(site.fn_def.as_ref().unwrap(), def));
        for scopes in [&call.scopes, &site.scopes] {
            assert!(matches!(scopes.as_slice(), [ScopeFrame::Block(stmts, pos)]
                if Rc::ptr_eq(stmts, &def.body) && *pos == index + 1));
        }
    }
}

#[test]
fn caller_arguments_stay_paired_across_shadowed_and_nested_bindings() {
    let files = sources(&[(
        "server/crates/demo/src/lib.rs",
        r#"
fn execute(query: &str) { sqlx::query(query); }
fn relay(column: &str, table: &str) {
    let query = format!("SELECT {column} FROM {table}");
    execute(&query);
}
fn run() {
    let name = "projects";
    relay("id", name);
    let name = "tickets";
    relay("title", name);
    for name in ["events", "messages"] {
        if let Some(column) = Some("body") { relay(column, name); }
    }
}
"#,
    )]);
    let result = extract(&files);
    assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
    let mut found = sqls(&result.catalog);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "SELECT body FROM events",
            "SELECT body FROM messages",
            "SELECT id FROM projects",
            "SELECT title FROM tickets",
        ]
    );
}

#[test]
fn resolves_literals_includes_macros_params_and_branches() {
    let files = sources(&[
        (
            "server/crates/demo/src/q.sql",
            "-- comment\nSELECT id FROM checklist.projects WHERE id = $1;",
        ),
        (
            "server/crates/demo/src/lib.rs",
            r#"
macro_rules! wrap {
    (@inner $x:expr) => { concat!("SELECT ", $x, " FROM checklist.projects") };
    ($x:expr) => { wrap!(@inner $x) };
}
const BOTH: [&str; 2] = ["DELETE FROM checklist.a", "DELETE FROM checklist.b"];
fn pick(mode: &str) -> Option<&'static str> {
    match mode {
        "a" => Some("SELECT 1 FROM checklist.messages"),
        _ => None,
    }
}
async fn helper(db: &mut sqlx::PgConnection, lock: &'static str) {
    let q = format!("SELECT 1 FROM checklist.objects {lock}");
    let _ = sqlx::query(sqlx::AssertSqlSafe(q)).execute(db).await;
}
async fn run(db: &mut sqlx::PgConnection, lock: bool, mode: &str) {
    let _ = sqlx::query(include_str!("q.sql")).execute(db).await;
    let _ = sqlx::query(wrap!("id")).execute(db).await;
    let [a, b] = BOTH;
    let _ = sqlx::query(a).execute(db).await;
    let _ = sqlx::query(b).execute(db).await;
    if let Some(stmt) = (!mode.is_empty()).then(|| pick(mode)).flatten() {
        let _ = sqlx::query(stmt).execute(db).await;
    }
    let mut s = "SELECT 1 FROM checklist.tickets".to_string();
    if lock { s.push_str(" FOR UPDATE"); }
    let _ = sqlx::query(sqlx::AssertSqlSafe(s)).execute(db).await;
    helper(db, "").await;
    helper(db, "FOR SHARE").await;
}
"#,
        ),
    ]);
    let res = extract(&files);
    assert!(res.unresolved.is_empty(), "{:?}", res.unresolved);
    let found = sqls(&res.catalog);
    for expected in [
        "SELECT id FROM checklist.projects WHERE id = $1",
        "SELECT id FROM checklist.projects",
        "DELETE FROM checklist.a",
        "DELETE FROM checklist.b",
        "SELECT 1 FROM checklist.messages",
        "SELECT 1 FROM checklist.tickets",
        "SELECT 1 FROM checklist.tickets FOR UPDATE",
        "SELECT 1 FROM checklist.objects",
        "SELECT 1 FROM checklist.objects FOR SHARE",
    ] {
        assert!(found.contains(&expected), "missing {expected} in {found:?}");
    }
}

#[test]
fn flags_unresolved_and_accepts_sql_variants() {
    let bad = sources(&[(
        "server/crates/demo/src/bad.rs",
        r#"
async fn run(db: &mut sqlx::PgConnection, dynamic: &str) {
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT * FROM checklist.t WHERE {dynamic}"))).execute(db).await;
}
"#,
    )]);
    assert_eq!(extract(&bad).unresolved.len(), 1);

    let good = sources(&[(
        "server/crates/demo/src/good.rs",
        r#"
async fn run(db: &mut sqlx::PgConnection) {
    let mut q = sqlx::QueryBuilder::new("SELECT 1");
    let _ = q.build().execute(db).await;
}
#[cfg(test)]
mod tests {
    fn sql_variants() -> [&'static str; 1] {
        ["SELECT 1 FROM checklist.projects"]
    }
    #[test]
    fn uses() { assert_eq!(sql_variants().len(), 1); }
}
"#,
    )]);
    let res = extract(&good);
    assert!(res.unresolved.is_empty(), "{:?}", res.unresolved);
    assert_eq!(sqls(&res.catalog), vec!["SELECT 1 FROM checklist.projects"]);
}

#[test]
fn detects_stale_catalog_and_function_hash_drift() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("checklist-quality-sql-{nanos}"));
    fs::create_dir_all(dir.join("server/sql")).unwrap();
    let files = sources(&[
        (
            "server/crates/demo/src/lib.rs",
            "async fn q(db: &mut sqlx::PgConnection) { let _ = sqlx::query(\"SELECT 1\").execute(db).await; }",
        ),
        (
            "server/crates/checklist-store-core/migrations/0001_init.sql",
            "CREATE OR REPLACE FUNCTION checklist.demo_fn() RETURNS void LANGUAGE sql AS $$ SELECT 1; $$;",
        ),
    ]);
    write_catalog(&dir, &files).unwrap();
    let issues = audit(&dir, &files).unwrap();
    assert!(
        issues.iter().any(|i| i.rule == "sql-function-stale"),
        "expected function stale: {issues:?}"
    );
    let changed = sources(&[(
        "server/crates/demo/src/lib.rs",
        "async fn q(db: &mut sqlx::PgConnection) { let _ = sqlx::query(\"SELECT 2\").execute(db).await; }",
    )]);
    let stale = audit(&dir, &changed).unwrap();
    assert!(
        stale.iter().any(|i| i.rule == "sql-catalog-stale"),
        "expected catalog stale: {stale:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn extracts_macro_wrapped_and_nested_sqlx_calls() {
    let files = sources(&[(
        "server/crates/demo/src/lib.rs",
        r#"
async fn run(db: &mut sqlx::PgConnection, flag: bool) {
    let _ = json!(sqlx::query_scalar::<_, i64>("SELECT 1 FROM checklist.storage_job_items").fetch_all(db).await);
    let _ = json!({ "k": sqlx::query_scalar("SELECT 2 FROM checklist.projects").fetch_one(db).await });
    let _ = matches!(timeout(sqlx::query("SELECT 3 FROM checklist.tickets").execute(db)).await, Ok(Ok(_)));
    let _ = matches!(sqlx::query("SELECT 4 FROM checklist.epics").execute(db).await, Ok(v) if v > 0);
    let _ = tokio::try_join!(
        sqlx::query("SELECT 5 FROM checklist.objects").execute(db),
        sqlx::query("SELECT 6 FROM checklist.messages").execute(db),
    );
    tokio::select! {
        _ = sqlx::query("SELECT 7 FROM checklist.events").execute(db) => {
            let q = "SELECT 8 FROM checklist.sessions";
            let _ = sqlx::query(q).execute(db).await;
        }
        _ = std::future::pending::<()>() => {}
    }
    let _ = vec![json!(matches!(sqlx::query("SELECT 9 FROM checklist.commands").execute(db).await, Ok(_)))];
    let _ = flag;
}
"#,
    )]);
    let res = extract(&files);
    assert!(res.unresolved.is_empty(), "{:?}", res.unresolved);
    let found = sqls(&res.catalog);
    for expected in [
        "SELECT 1 FROM checklist.storage_job_items",
        "SELECT 2 FROM checklist.projects",
        "SELECT 3 FROM checklist.tickets",
        "SELECT 4 FROM checklist.epics",
        "SELECT 5 FROM checklist.objects",
        "SELECT 6 FROM checklist.messages",
        "SELECT 7 FROM checklist.events",
        "SELECT 8 FROM checklist.sessions",
        "SELECT 9 FROM checklist.commands",
    ] {
        assert!(found.contains(&expected), "missing {expected} in {found:?}");
    }
}

#[test]
fn extracts_multiline_aliased_and_all_sqlx_entrypoint_imports() {
    let files = sources(&[
        (
            "server/crates/demo/src/q.sql",
            "SELECT 99 FROM checklist.projects",
        ),
        (
            "server/crates/demo/src/lib.rs",
            r#"
use sqlx::{
    query as q,
    query_as_unchecked,
    query_file_as_unchecked,
    query_scalar_with as qsw,
    query_with,
    raw_sql as exec_raw,
    QueryBuilder as QB,
};
use sqlx as dbx;

async fn run(db: &mut sqlx::PgConnection) {
    let _ = q("SELECT 1 FROM checklist.projects").execute(db).await;
    let _ = exec_raw("SELECT 2 FROM checklist.tickets").execute(db).await;
    let _ = query_with("SELECT 3 FROM checklist.epics", ()).execute(db).await;
    let _ = qsw("SELECT 4 FROM checklist.objects", ()).fetch_one(db).await;
    let _ = query_as_unchecked!(Row, "SELECT 5 FROM checklist.messages").fetch_all(db).await;
    let _ = query_file_as_unchecked!(Row, "src/q.sql").fetch_all(db).await;
    let _ = dbx::query_unchecked!("SELECT 6 FROM checklist.commands").execute(db).await;
    let _ = QB::new("SELECT 7");
    let _ = other.q("not a sqlx call");
}
"#,
        ),
    ]);
    let res = extract(&files);
    assert_eq!(
        res.unresolved.len(),
        1,
        "only QB::new should be unresolved: {:?}",
        res.unresolved
    );
    let found = sqls(&res.catalog);
    for expected in [
        "SELECT 1 FROM checklist.projects",
        "SELECT 2 FROM checklist.tickets",
        "SELECT 3 FROM checklist.epics",
        "SELECT 4 FROM checklist.objects",
        "SELECT 5 FROM checklist.messages",
        "SELECT 6 FROM checklist.commands",
        "SELECT 99 FROM checklist.projects",
    ] {
        assert!(found.contains(&expected), "missing {expected} in {found:?}");
    }
    assert!(!found.contains(&"not a sqlx call"));
}

#[test]
fn fails_closed_on_unhandled_sql_local_mutations() {
    let cases = [
        (
            "else",
            r#"if flag { sql.push_str(" A"); } else { sql.push_str(" B"); }"#,
        ),
        (
            "reassign",
            r#"sql = format!("SELECT 2 FROM checklist.projects");"#,
        ),
        (
            "match",
            r#"match flag { true => sql.push_str(" A"), false => {} }"#,
        ),
        ("for", r#"for _ in 0..2 { sql.push_str(" A"); }"#),
        ("while", r#"while flag { sql.push_str(" A"); }"#),
        ("mut-helper", r#"append_clause(&mut sql);"#),
        ("let-mut-helper", r#"let _ = append_clause(&mut sql);"#),
        ("clear", r#"sql.clear();"#),
    ];
    for (label, mutate) in cases {
        let src = format!(
            "async fn run(db: &mut sqlx::PgConnection, flag: bool) {{\n\
             let mut sql = \"SELECT 1 FROM checklist.projects\".to_string();\n\
             {mutate}\n\
             let _ = sqlx::query(sqlx::AssertSqlSafe(sql)).execute(db).await;\n\
             }}"
        );
        let entries = [("server/crates/demo/src/lib.rs", src.as_str())];
        let files = sources(&entries);
        let res = extract(&files);
        assert!(
            !res.unresolved.is_empty(),
            "case {label} should fail closed, got catalog {:?}",
            sqls(&res.catalog)
        );
    }
    let readonly = sources(&[(
        "server/crates/demo/src/ok.rs",
        r#"
async fn run(db: &mut sqlx::PgConnection, lock: bool) {
    let mut sql = "SELECT 1 FROM checklist.projects".to_string();
    let _len = sql.len();
    if lock { sql.push_str(" FOR SHARE"); }
    let _ = sqlx::query(sqlx::AssertSqlSafe(sql)).execute(db).await;
}
"#,
    )]);
    let ok = extract(&readonly);
    assert!(ok.unresolved.is_empty(), "{:?}", ok.unresolved);
    let mut found = sqls(&ok.catalog);
    found.sort_unstable();
    assert_eq!(
        found,
        vec![
            "SELECT 1 FROM checklist.projects",
            "SELECT 1 FROM checklist.projects FOR SHARE",
        ]
    );
}
