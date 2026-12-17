use std::fs;
use std::path::Path;
use std::time::Instant;

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection, PgPool};

use super::seed_sql::{EVENT_PARTITIONS, SEED_STATEMENTS};

pub(super) fn load_production_stats(root: &Path) -> Value {
    let path = root.join("server/sql/production-stats.json");
    let text = fs::read_to_string(&path).expect("read server/sql/production-stats.json");
    serde_json::from_str(&text).expect("parse server/sql/production-stats.json")
}

pub(super) async fn populate(pool: &PgPool, root: &Path) {
    let started = Instant::now();
    let stats = load_production_stats(root);
    let mut conn = pool.acquire().await.expect("acquire seed connection");
    seed_rows(&mut conn).await;
    analyze_seeded(&mut conn).await;
    restore_relation_stats(&mut conn, &stats).await;
    restore_attribute_stats(&mut conn, &stats).await;
    restore_enum_mcvs(&mut conn).await;
    eprintln!(
        "sql_plans: seeded production-shaped PG 19 fixture in {:.1}s",
        started.elapsed().as_secs_f64()
    );
}

async fn seed_rows(conn: &mut PgConnection) {
    for stmt in [
        "SET session_replication_role = replica",
        "SET synchronous_commit = off",
        "SET maintenance_work_mem = '128MB'",
        "SET work_mem = '32MB'",
    ] {
        sqlx::query(stmt).execute(&mut *conn).await.expect(stmt);
    }
    for ddl in EVENT_PARTITIONS {
        sqlx::query(AssertSqlSafe(*ddl))
            .execute(&mut *conn)
            .await
            .expect("create event partition");
    }
    disable_autovacuum(conn).await;
    for (label, sql) in SEED_STATEMENTS {
        sqlx::raw_sql(AssertSqlSafe(*sql))
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("seed {label} failed: {e}"));
    }
}

async fn analyze_seeded(conn: &mut PgConnection) {
    for (sql, msg) in [
        (
            "SET session_replication_role = origin",
            "restore replication role",
        ),
        (
            "SET default_statistics_target = 300",
            "raise analyze target for deterministic full-table sample",
        ),
        ("ANALYZE", "ANALYZE seeded database"),
        (
            "SET default_statistics_target = 100",
            "restore default_statistics_target",
        ),
    ] {
        sqlx::query(sql).execute(&mut *conn).await.expect(msg);
    }
}

async fn disable_autovacuum(conn: &mut PgConnection) {
    sqlx::raw_sql(
        "DO $$ DECLARE r record; BEGIN
            FOR r IN SELECT c.oid::regclass AS rel
                FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = 'checklist' AND c.relkind = 'r'
            LOOP
                EXECUTE format('ALTER TABLE %s SET (autovacuum_enabled = false)', r.rel);
            END LOOP;
        END $$",
    )
    .execute(&mut *conn)
    .await
    .expect("disable autovacuum on seeded fixture tables");
}

async fn restore_relation_stats(conn: &mut PgConnection, stats: &Value) {
    let Some(relations) = stats["relations"].as_array() else {
        return;
    };
    for rel in relations {
        restore_one_relation(conn, rel).await;
    }
}

async fn restore_one_relation(conn: &mut PgConnection, rel: &Value) {
    let Some(name) = rel["rel"].as_str() else {
        return;
    };
    if rel["kind"].as_str() != Some("r") {
        return;
    }
    let tuples = rel["tuples"].as_f64().unwrap_or(0.0) as f32;
    if tuples <= 0.0 {
        return;
    }
    let actual_pages: Option<i32> = sqlx::query_scalar(
        "SELECT GREATEST((pg_relation_size(c.oid) / 8192)::int, 1)
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'checklist' AND c.relname = $1",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .expect("query actual pages");
    let Some(pages) = actual_pages else {
        return;
    };
    sqlx::query(
        "SELECT pg_restore_relation_stats(
            'schemaname', 'checklist', 'relname', $1::text,
            'version', 190000, 'relpages', $2::int, 'reltuples', $3::real)",
    )
    .bind(name)
    .bind(pages)
    .bind(tuples)
    .execute(&mut *conn)
    .await
    .unwrap_or_else(|e| panic!("restore relation stats for {name}: {e}"));
}

async fn restore_attribute_stats(conn: &mut PgConnection, stats: &Value) {
    let Some(entries) = stats["stats"].as_array() else {
        return;
    };
    for entry in entries {
        restore_one_attribute(conn, entry).await;
    }
}

async fn restore_one_attribute(conn: &mut PgConnection, entry: &Value) {
    let (Some(rel), Some(col)) = (entry["rel"].as_str(), entry["col"].as_str()) else {
        return;
    };
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_attribute a
            JOIN pg_class c ON c.oid = a.attrelid
            JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = 'checklist' AND c.relname = $1 AND a.attname = $2
              AND a.attnum > 0 AND NOT a.attisdropped)",
    )
    .bind(rel)
    .bind(col)
    .fetch_one(&mut *conn)
    .await
    .expect("check attribute exists");
    if !exists {
        return;
    }
    let inherited = entry["inherited"].as_bool().unwrap_or(false);
    let null_frac = entry["null_frac"].as_f64().unwrap_or(0.0) as f32;
    let avg_width = entry["avg_width"].as_i64().unwrap_or(8).max(1) as i32;
    let n_distinct = entry["n_distinct"].as_f64().unwrap_or(0.0) as f32;
    let correlation = entry["correlation"].as_f64().map(|v| v as f32);
    let _ = sqlx::query(
        "SELECT pg_restore_attribute_stats(
            'schemaname', 'checklist', 'relname', $1::text, 'attname', $2::text,
            'inherited', $3::boolean, 'version', 190000,
            'null_frac', $4::real, 'avg_width', $5::int, 'n_distinct', $6::real,
            'correlation', $7::real)",
    )
    .bind(rel)
    .bind(col)
    .bind(inherited)
    .bind(null_frac)
    .bind(avg_width)
    .bind(n_distinct)
    .bind(correlation)
    .execute(&mut *conn)
    .await;
}

async fn restore_enum_mcvs(conn: &mut PgConnection) {
    let mcvs: &[(&str, &str, &str, &[f32])] = &[
        (
            "operations",
            "state",
            "{succeeded,failed,queued}",
            &[0.99_f32, 0.009, 0.001],
        ),
        (
            "storage_job_items",
            "section",
            "{objects,manifests}",
            &[0.97_f32, 0.03],
        ),
        (
            "storage_job_items",
            "state",
            "{done,pending}",
            &[0.995_f32, 0.005],
        ),
    ];
    for (rel, col, vals, freqs) in mcvs {
        sqlx::query(
            "SELECT pg_restore_attribute_stats(
                'schemaname', 'checklist', 'relname', $1::text, 'attname', $2::text,
                'inherited', false, 'version', 190000,
                'null_frac', 0.0::real, 'avg_width', 10, 'n_distinct', $3::real,
                'most_common_vals', $4::text, 'most_common_freqs', $5::real[])",
        )
        .bind(*rel)
        .bind(*col)
        .bind(freqs.len() as f32)
        .bind(*vals)
        .bind(*freqs)
        .execute(&mut *conn)
        .await
        .unwrap_or_else(|e| panic!("restore MCV for {rel}.{col}: {e}"));
    }
}
