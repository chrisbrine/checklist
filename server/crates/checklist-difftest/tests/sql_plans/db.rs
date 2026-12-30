use std::path::{Path, PathBuf};

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection};
use tokio::sync::OnceCell;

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

pub(super) async fn shared_db() -> Option<&'static SeededDb> {
    if !checklist_test_pg::has_disposable_db("sql_plans") {
        return None;
    }
    let seeded = SHARED
        .get_or_init(|| async {
            let ep = checklist_test_pg::disposable_endpoint();
            let name = checklist_test_pg::clone_migrated_database(&ep, "sql_plans").await;
            let pool = PgPoolOptions::new()
                .max_connections(4)
                .connect_with(ep.clone().database(&name))
                .await
                .expect("connect seeded sql_plans database");
            super::seed::populate(&pool, &repo_root()).await;
            pool.close().await;
            SeededDb { endpoint: ep, name }
        })
        .await;
    Some(seeded)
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
