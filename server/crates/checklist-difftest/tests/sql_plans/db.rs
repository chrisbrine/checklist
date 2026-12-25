use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Once;
use std::{env, process};

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::sync::OnceCell;
use uuid::Uuid;

pub(super) struct SeededDb {
    pub(super) endpoint: PgConnectOptions,
    pub(super) name: String,
}

impl SeededDb {
    pub(super) async fn connect(&self) -> PgConnection {
        PgConnection::connect_with(&self.endpoint.clone().database(&self.name))
            .await
            .expect("connect seeded sql_plans database")
    }
}

static SHARED: OnceCell<SeededDb> = OnceCell::const_new();

pub(super) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repo root")
        .to_path_buf()
}

pub(super) fn disposable_endpoint() -> PgConnectOptions {
    let dsn = env::var_os("CHECKLIST_TEST_DATABASE_URL").unwrap_or_else(|| {
        static SKIP: Once = Once::new();
        SKIP.call_once(|| {
            let mut err = io::stderr();
            let _ = writeln!(err, "sql_plans skipped: CHECKLIST_TEST_DATABASE_URL unset");
            process::exit(0);
        });
        unreachable!();
    });
    let ep = PgConnectOptions::from_str(dsn.to_str().expect("UTF-8 URL")).expect("db URL");
    assert_eq!(ep.get_host(), "127.0.0.1", "disposable loopback only");
    ep
}

pub(super) async fn shared_db() -> &'static SeededDb {
    SHARED
        .get_or_init(|| async {
            let ep = disposable_endpoint();
            let name = create_migrated_db(&ep).await;
            let pool = PgPoolOptions::new()
                .max_connections(4)
                .connect_with(ep.clone().database(&name))
                .await
                .expect("connect seeded sql_plans database");
            super::seed::populate(&pool, &repo_root()).await;
            pool.close().await;
            SeededDb { endpoint: ep, name }
        })
        .await
}

async fn create_migrated_db(endpoint: &PgConnectOptions) -> String {
    let mut control = PgConnection::connect_with(endpoint)
        .await
        .expect("connect control postgres");
    let ver: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&mut control)
        .await
        .expect("read server_version_num");
    let num: u32 = ver.parse().expect("numeric server_version_num");
    assert!((190_000..200_000).contains(&num), "PostgreSQL 19 required");
    let db = format!("sql_plans_{}", Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {db}")))
        .execute(&mut control)
        .await
        .expect("create sql_plans database");
    let _ = control.close().await;

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(endpoint.clone().database(&db))
        .await
        .expect("connect new sql_plans database");
    checklist_store_core::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .expect("migrate sql_plans database");
    pool.close().await;
    db
}

pub(super) async fn apply_planner_settings(conn: &mut PgConnection, settings: &serde_json::Value) {
    let Some(map) = settings.as_object() else {
        return;
    };
    for (key, val) in map {
        let Some(raw) = val.as_str() else {
            continue;
        };
        if !matches!(
            key.as_str(),
            "random_page_cost"
                | "seq_page_cost"
                | "effective_cache_size"
                | "effective_io_concurrency"
                | "enable_partition_pruning"
                | "jit"
                | "max_parallel_workers_per_gather"
                | "work_mem"
                | "default_statistics_target"
        ) {
            continue;
        }
        sqlx::query("SELECT set_config($1, $2, false)")
            .bind(key)
            .bind(raw)
            .execute(&mut *conn)
            .await
            .expect("apply planner GUC");
    }
}
