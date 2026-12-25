//! Live PostgreSQL 19 regression: B5 (non-superuser Nalgrove README role grants).
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

pub(crate) async fn b5_nalgrove_role_grants() {
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let connect = PgConnectOptions::from_str(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    let admin = PgPoolOptions::new().max_connections(2).connect_with(connect.clone()).await.unwrap();
    let suffix = &Uuid::new_v4().simple().to_string()[..8];
    let db = format!("b5_grants_{suffix}");
    let roles = NalgroveRoles::new(suffix);
    setup_role_grant_db(&admin, &db, &roles).await;
    migrate_as_role(connect.get_port(), &db, &roles.migration).await;
    apply_readme_grants(&tools, connect.get_port(), &db, &roles).await;
    verify_recovery_role(connect.get_port(), &db, &roles.recovery).await;
    verify_api_role_readonly(connect.get_port(), &db, &roles.api_login).await;
    cleanup_role_grant_db(&admin, &db, &roles).await;
    admin.close().await;
}

struct NalgroveRoles {
    migration: String,
    api: String,
    api_login: String,
    recovery: String,
    dump: String,
    edge: String,
}

impl NalgroveRoles {
    fn new(suffix: &str) -> Self {
        Self {
            migration: format!("cl_mig_{suffix}"),
            api: format!("cl_api_{suffix}"),
            api_login: format!("cl_apilogin_{suffix}"),
            recovery: format!("cl_rec_{suffix}"),
            dump: format!("cl_dump_{suffix}"),
            edge: format!("cl_edge_{suffix}"),
        }
    }
}

async fn setup_role_grant_db(admin: &PgPool, db: &str, r: &NalgroveRoles) {
    let stmts = [
        format!("CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.migration),
        format!("CREATE ROLE {} NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.api),
        format!("CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.api_login),
        format!("CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.recovery),
        format!("CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.dump),
        format!("CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT", r.edge),
        format!("GRANT {} TO {}", r.api, r.api_login),
        format!("CREATE DATABASE {db} OWNER {}", r.migration),
        format!("ALTER ROLE {} IN DATABASE {db} SET role = {}", r.api_login, r.api),
    ];
    for s in stmts {
        sqlx::query(sqlx::AssertSqlSafe(s)).execute(admin).await.unwrap();
    }
}

async fn migrate_as_role(port: u16, db: &str, role: &str) {
    let url = format!("postgresql://{role}@127.0.0.1:{port}/{db}?sslmode=disable");
    let pool = PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
    checklist_store_core::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    pool.close().await;
}

async fn apply_readme_grants(tools: &Path, port: u16, db: &str, r: &NalgroveRoles) {
    let readme = include_str!("../../../../../deploy/nalgrove/README.md");
    let start = readme.find("BEGIN;\n").unwrap();
    let end = readme[start..].find("COMMIT;\n").unwrap() + start + "COMMIT;\n".len();
    let mut child = tokio::process::Command::new(tools.join("psql"))
        .args([
            "-X", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p", &port.to_string(),
            "-U", "postgres", "-d", db, "-v", &format!("target_db={db}"),
            "-v", &format!("migration={}", r.migration), "-v", &format!("api={}", r.api),
            "-v", &format!("api_login={}", r.api_login), "-v", &format!("recovery={}", r.recovery),
            "-v", &format!("dump={}", r.dump), "-v", &format!("edge={}", r.edge),
        ])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(&readme.as_bytes()[start..end]).await.unwrap();
    let out = child.wait_with_output().await.unwrap();
    assert!(out.status.success(), "README grants failed: {}", String::from_utf8_lossy(&out.stderr));
}

async fn verify_recovery_role(port: u16, db: &str, role: &str) {
    let pool = PgPoolOptions::new().max_connections(1)
        .connect(&format!("postgresql://{role}@127.0.0.1:{port}/{db}?sslmode=disable"))
        .await.unwrap();
    let (ledger, rp, sw): (String, bool, bool) = sqlx::query_as(
        "SELECT (SELECT encode(sha256(convert_to(COALESCE(string_agg(version::text||':'||encode(checksum,'hex')||':'||success::text||E'\\n','' ORDER BY version),''),'UTF8')),'hex') FROM public._sqlx_migrations),
                has_function_privilege(current_user,'pg_catalog.pg_create_restore_point(text)','EXECUTE'),
                has_function_privilege(current_user,'pg_catalog.pg_switch_wal()','EXECUTE')",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!((ledger.len(), rp, sw), (64, true, true));
    let _: String = sqlx::query_scalar("SELECT pg_create_restore_point('b5_grant_check')::text")
        .fetch_one(&pool).await.unwrap();
    let _: String = sqlx::query_scalar("SELECT pg_switch_wal()::text")
        .fetch_one(&pool).await.unwrap();
    assert_recovery_table_privs(&pool).await;
    pool.close().await;
}

async fn assert_recovery_table_privs(pool: &PgPool) {
    for tbl in ["checklist.backup_sealed_objects", "checklist.backup_generation_deltas"] {
        for p in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let ok: bool = sqlx::query_scalar("SELECT has_table_privilege(current_user, $1, $2)")
                .bind(tbl).bind(p).fetch_one(pool).await.unwrap();
            assert!(ok, "recovery missing {p} on {tbl}");
        }
    }
}

async fn verify_api_role_readonly(port: u16, db: &str, api_login: &str) {
    let pool = PgPoolOptions::new().max_connections(1)
        .connect(&format!("postgresql://{api_login}@127.0.0.1:{port}/{db}?sslmode=disable"))
        .await.unwrap();
    for tbl in ["checklist.backup_sealed_objects", "checklist.backup_generation_deltas"] {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {tbl}")))
            .fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);
        assert_dml_denied(&pool, tbl).await;
    }
    pool.close().await;
}

async fn assert_dml_denied(pool: &PgPool, tbl: &str) {
    for dml in [format!("DELETE FROM {tbl}"), format!("TRUNCATE TABLE {tbl}"), format!("UPDATE {tbl} SET verified_at=now()")] {
        let err = sqlx::query(sqlx::AssertSqlSafe(dml)).execute(pool).await.unwrap_err();
        assert_eq!(err.as_database_error().and_then(|e| e.code()).as_deref(), Some("42501"));
    }
}

async fn cleanup_role_grant_db(admin: &PgPool, db: &str, r: &NalgroveRoles) {
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")))
        .execute(admin).await.unwrap();
    for role in [&r.api_login, &r.api, &r.recovery, &r.dump, &r.edge, &r.migration] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE IF EXISTS {role}")))
            .execute(admin).await.unwrap();
    }
}
