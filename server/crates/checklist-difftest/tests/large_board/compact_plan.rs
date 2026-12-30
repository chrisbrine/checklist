//! CL-715: the narrow row SQL reads the requested page of tickets through the primary key
//! on a selective page and serializes far less for a title-only page than for wide keys.
use super::compact_seed::seed_board;
use super::*;

const NARROW: &str = include_str!("../../../checklist-store-tickets/src/narrow.sql");

/// The plan nodes (type, relation and index), and the serialized output in kB.
async fn explain(pool: &PgPool, ids: &[String], keys: &[&str]) -> (String, u64) {
    let sql = format!("EXPLAIN (ANALYZE, BUFFERS, SERIALIZE BINARY, FORMAT JSON) {NARROW}");
    let plan: Value = sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(PROJECT)
        .bind(ids)
        .bind(keys)
        .fetch_one(pool)
        .await
        .unwrap();
    let kb = plan[0]["Serialization"]["Output Volume"].as_u64().unwrap();
    let mut nodes = Vec::new();
    collect(&plan[0]["Plan"], &mut nodes);
    (nodes.join(" > "), kb)
}

fn collect(node: &Value, out: &mut Vec<String>) {
    let mut label = node["Node Type"].as_str().unwrap_or("?").to_owned();
    for field in ["Relation Name", "Index Name"] {
        if let Some(name) = node[field].as_str() {
            label.push(':');
            label.push_str(name);
        }
    }
    if let Some(parent) = node["Parent Relationship"].as_str() {
        label.push('/');
        label.push_str(parent);
    }
    out.push(label);
    for child in node["Plans"].as_array().into_iter().flatten() {
        collect(child, out);
    }
}

#[checklist_test_pg::pg_test]
async fn narrow_sql_uses_the_ticket_key_and_returns_only_asked_keys() {
    let f = Fixture::new().await;
    seed_board(&f.pool).await;
    sqlx::query("ANALYZE checklist.tickets")
        .execute(&f.pool)
        .await
        .unwrap();
    let title = ["id", "key", "revision", "title"];
    let wide = ["id", "title", "brief", "acceptance", "risk_notes"];
    for page in [20, 200] {
        let ids: Vec<String> = (1..=page).map(|i| format!("cr-{}", i * 5)).collect();
        let (plan, title_kb) = explain(&f.pool, &ids, &title).await;
        let (_, wide_kb) = explain(&f.pool, &ids, &wide).await;
        println!(
            "CL715 plan page={page} {plan} title_output_kb={title_kb} wide_output_kb={wide_kb}"
        );
        assert!(wide_kb > 10 * title_kb.max(1), "{title_kb} {wide_kb}");
        assert!(page != 20 || plan.contains("tickets_pkey"), "{plan}");
    }
}
