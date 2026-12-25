//! Disposable PostgreSQL 19 workload fixture container.

use super::fixture_env::{S3Stub, enroll_agents, enroll_browser, init_local_recovery};
use super::fixture_seed::seed_corpus;
use super::pg_stats::{read_latest_migration, read_postgres_version};
use super::report::CorpusIdentity;
use super::window::BuildIdentity;
use super::wire::WorkloadWireProxy;
use crate::identity_fixture::Fixture;
use checklist_object_recovery::backups::Captures;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::Credentials;
use checklist_store_runtime::{Store, identity::BrowserRequest};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, atomic::AtomicUsize};
use tokio::sync::OnceCell;
use uuid::Uuid;

static TEMPLATE_DB: OnceCell<String> = OnceCell::const_new();

pub(crate) const MANAGED_BUCKET: &str = "wl-managed";
pub(crate) const CANARY_TICKET_BODY: &str = "SYNTH_TICKET_CONTENT_CANARY_CL717";
pub(crate) const CANARY_RAW_ARG: &str = "SYNTH_RAW_ARGUMENT_CANARY_CL717";

pub(crate) fn test_database_endpoint() -> Option<PgConnectOptions> {
    let raw = std::env::var_os("CHECKLIST_TEST_DATABASE_URL")?;
    let opts = PgConnectOptions::from_str(raw.to_str().expect("UTF-8 DSN")).expect("valid PG DSN");
    assert_eq!(opts.get_host(), "127.0.0.1", "disposable loopback PG only");
    Some(opts)
}

pub(crate) struct WorkloadFixture {
    pub(crate) db_name: String,
    pub(crate) f: Fixture,
    pub(crate) side_pool: PgPool,
    pub(crate) control_pool: PgPool,
    pub(crate) proxy: WorkloadWireProxy,
    pub(crate) agent_a: Credentials,
    pub(crate) agent_b: Credentials,
    pub(crate) browser: Credentials,
    pub(crate) browser_session: String,
    pub(crate) capture: Captures,
    pub(crate) scratch_dir: PathBuf,
    pub(crate) build: BuildIdentity,
    pub(crate) corpus: CorpusIdentity,
    _s3: S3Stub,
}

impl WorkloadFixture {
    pub(crate) async fn new(endpoint: &PgConnectOptions) -> Self {
        let db_name = clone_workload_database(endpoint).await;
        let (side_pool, workload_pool, control_pool, proxy, identity) =
            init_pools(endpoint, &db_name).await;
        let f = Fixture::with_owner(workload_pool, identity, Arc::new(AtomicUsize::new(0))).await;
        f.store.prepare_event_window().await.unwrap();
        let s3 = S3Stub::start().await;
        let managed = s3.storage(MANAGED_BUCKET);
        let (scratch_dir, recovery) = init_local_recovery().await;
        let capture = Captures::new(
            f.pool.clone(),
            identity.incarnation,
            managed.clone(),
            recovery,
        )
        .unwrap();

        let seed_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(endpoint.clone().database(&db_name))
            .await
            .unwrap();
        let corpus = seed_corpus(&seed_pool, &managed).await;
        seed_pool.close().await;
        let (agent_a, agent_b) = enroll_agents(&f).await;
        let (browser, browser_session) = enroll_browser(&f).await;
        let build = read_build_identity(endpoint, &side_pool, &f).await;
        sqlx::query("SELECT pg_stat_force_next_flush()")
            .execute(&side_pool)
            .await
            .unwrap();

        Self {
            db_name,
            f,
            side_pool,
            control_pool,
            proxy,
            agent_a,
            agent_b,
            browser,
            browser_session,
            capture,
            scratch_dir,
            build,
            corpus,
            _s3: s3,
        }
    }

    pub(crate) fn browser_request(&self) -> BrowserRequest {
        BrowserRequest {
            access: self.browser.access_token.clone(),
            login: "wl-reader".into(),
            origin: "https://checklist-web.nalgrove.home.arpa:8444".into(),
            session: self.browser_session.clone(),
        }
    }
}

async fn clone_workload_database(endpoint: &PgConnectOptions) -> String {
    let tpl = TEMPLATE_DB
        .get_or_init(|| create_migrated_template(endpoint))
        .await;
    let mut ctrl = PgConnection::connect_with(endpoint).await.unwrap();
    let db = format!("identity_{}", Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!(
        "CREATE DATABASE {db} TEMPLATE {tpl}"
    )))
    .execute(&mut ctrl)
    .await
    .unwrap();
    let _ = ctrl.close().await;
    db
}

async fn create_migrated_template(endpoint: &PgConnectOptions) -> String {
    let mut ctrl = PgConnection::connect_with(endpoint).await.unwrap();
    let tpl = format!(
        "identity_tpl_{}_{}",
        std::process::id(),
        Uuid::new_v4().simple()
    );
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {tpl}")))
        .execute(&mut ctrl)
        .await
        .unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.clone().database(&tpl))
        .await
        .unwrap();
    Store::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    sqlx::query(
        "DO $$ DECLARE r record; BEGIN \
           FOR r IN SELECT n.nspname, c.relname FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'checklist' AND c.relkind = 'r' LOOP \
             EXECUTE format( \
               'ALTER TABLE %I.%I SET (autovacuum_enabled = false)', \
               r.nspname, r.relname \
             ); \
           END LOOP; \
         END $$",
    )
    .execute(&pool)
    .await
    .expect("disable autovacuum on workload template tables");
    sqlx::query("VACUUM ANALYZE")
        .execute(&pool)
        .await
        .expect("vacuum analyze workload template");
    pool.close().await;
    for _ in 0..100 {
        let active: i64 =
            sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = $1")
                .bind(&tpl)
                .fetch_one(&mut ctrl)
                .await
                .unwrap();
        if active == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    let _ = ctrl.close().await;
    tpl
}

async fn init_pools(
    endpoint: &PgConnectOptions,
    db_name: &str,
) -> (PgPool, PgPool, PgPool, WorkloadWireProxy, Identity) {
    let side_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.clone().database(db_name))
        .await
        .unwrap();
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::initialize(&side_pool, identity, InitialMode::Writable)
        .await
        .unwrap();
    let proxy = WorkloadWireProxy::start(endpoint).await;
    let workload_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(proxy.connect_options(endpoint, db_name))
        .await
        .unwrap();
    let control_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(endpoint.clone())
        .await
        .unwrap();
    (side_pool, workload_pool, control_pool, proxy, identity)
}

async fn read_build_identity(
    endpoint: &PgConnectOptions,
    side_pool: &PgPool,
    f: &Fixture,
) -> BuildIdentity {
    let mut ctrl = PgConnection::connect_with(endpoint).await.unwrap();
    let pg_ver = read_postgres_version(&mut ctrl).await;
    let _ = ctrl.close().await;
    let latest_mig = read_latest_migration(side_pool).await;
    let diag = f
        .service
        .compatibility_read(
            &f.owner.access_token,
            None,
            "diagnostics_summary",
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let exe_sha = diag["service"]["executable_sha256"]
        .as_str()
        .map(str::to_owned);
    let started_at = diag["service"]["started_at"].as_str().map(str::to_owned);
    BuildIdentity::current(pg_ver, latest_mig, exe_sha, started_at)
}
