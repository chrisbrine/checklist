use super::super::{KEY, ORIGIN, REGION, SECRET};
use super::*;
use sqlx::{ConnectOptions, postgres::{PgConnectOptions, PgPoolOptions}};
use std::str::FromStr;

const MIGRATIONS: [&str; 7] = [
    include_str!("../../../../../checklist-store-core/migrations/020000_baseline.sql"),
    include_str!("../../../../../checklist-store-core/migrations/020001_baseline_reservations.sql"),
    include_str!("../../../../../checklist-store-core/migrations/020002_baseline_transfers.sql"),
    include_str!("../../../../../checklist-store-core/migrations/020100_identity.sql"),
    include_str!("../../../../../checklist-store-core/migrations/030100_projects.sql"),
    include_str!("../../../../../checklist-store-core/migrations/040100_object_lifecycle.sql"),
    include_str!("../../../../../checklist-store-core/migrations/040200_object_retention.sql"),
];

struct OwnedPg {
    url: String,
    pool: PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    project: String,
    signer: Signer,
}

impl OwnedPg {
    fn as_env(&self) -> PgEnv<'_> {
        PgEnv {
            url: &self.url,
            pool: &self.pool,
            server_id: self.server_id,
            incarnation: self.incarnation,
            project: &self.project,
            signer: &self.signer,
        }
    }
}

async fn apply_migrations(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for sql in MIGRATIONS {
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

async fn connect_owned_pg(base: &str) -> OwnedPg {
    let opts = PgConnectOptions::from_str(base).unwrap().disable_statement_logging();
    assert_eq!(opts.get_host(), "127.0.0.1");
    let db = format!("fixture_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
        .execute(&admin).await.unwrap();
    admin.close().await;
    let mut parsed = reqwest::Url::parse(base).unwrap();
    parsed.set_path(&db);
    let url = parsed.to_string();
    let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
    apply_migrations(&pool).await;
    let (server_id, incarnation, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4().to_string());
    seed_root_rows(&pool, server_id, incarnation, &project).await;
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    let signer = Signer::new(ORIGIN, REGION, KEY, SECRET, buckets).unwrap();
    OwnedPg { url, pool, server_id, incarnation, project, signer }
}

async fn seed_root_rows(pool: &PgPool, server_id: Uuid, incarnation: Uuid, project: &str) {
    sqlx::query(
        "WITH inst AS (
           INSERT INTO checklist.installation(server_id, incarnation, admission_mode)
           VALUES ($1, $2, 'writable')
         )
         INSERT INTO checklist.projects(
           id, name, key_prefix, revision, agent_rule_changes, policy_revision,
           taxonomy_revision, settings_revision, context_revision, closed_days,
           next_ticket_number, next_epic_number, next_triage_number
         ) VALUES ($3, 'PutCompletion', 'PC', 1, 'owner_only', 1, 1, 1, 1, 30, 1, 1, 1)",
    )
    .bind(server_id)
    .bind(incarnation)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn put_completion_retries_past_transient_retention_lock() {
    let Some(base) = std::env::var("CHECKLIST_TEST_DATABASE_URL")
        .ok()
        .or_else(|| std::env::var("CHECKLIST_2C_DATABASE").ok())
    else {
        eprintln!("put_completion skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let pg = connect_owned_pg(&base).await;
    super::check_env(&pg.as_env()).await;
}
