use serde_json::Value;
use sqlx::PgConnection;

pub(crate) async fn install(conn: &mut PgConnection) {
    sqlx::raw_sql(
        "CREATE FUNCTION pg_temp.generic_plan(statement text) RETURNS jsonb
         LANGUAGE plpgsql AS $$
         DECLARE plan jsonb;
         BEGIN
             EXECUTE 'EXPLAIN (GENERIC_PLAN, FORMAT JSON) ' || statement INTO plan;
             RETURN plan;
         END $$;
         SET enable_seqscan = off;
         SET plan_cache_mode = force_generic_plan;",
    )
    .execute(&mut *conn)
    .await
    .expect("install pg_temp.generic_plan");
}

pub(crate) async fn explain(conn: &mut PgConnection, sql: &str) -> String {
    sqlx::query_scalar::<_, Value>("SELECT pg_temp.generic_plan($1)")
        .bind(sql)
        .fetch_one(&mut *conn)
        .await
        .expect("explain generic plan")
        .to_string()
}
