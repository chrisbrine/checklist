//! Database bootstrap and loopback `EdgeService` startup for `CL-747` integration tests.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use axum_server::Handle;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, EdgeService, EdgeServiceParts, EgressConfig, EgressHttpClient,
    IntegrationEdgeClient, IntegrationKeyRing, RateLimitScheduler, serve_edge,
};
use checklist_store_core::{Identity, InitialMode};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

pub(super) fn resolve_pg_url() -> String {
    std::env::var("CHECKLIST_STORE_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("CHECKLIST_TEST_DATABASE_URL"))
        .expect("set CHECKLIST_STORE_TEST_DATABASE_URL or CHECKLIST_TEST_DATABASE_URL")
}

pub(super) async fn create_temp_db(admin_url: &str) -> (String, String) {
    let port = admin_url
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .filter(|p| p.parse::<u16>().is_ok())
        .expect("loopback PG URL with explicit port")
        .to_owned();
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("connect admin PG");
    let db_name = format!("cl747_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .expect("create runner test db");
    admin.close().await;
    (port, db_name)
}

pub(super) async fn drop_temp_db(admin_url: &str, db_name: &str) {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("connect admin for drop");
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .expect("drop temp db");
    admin.close().await;
}

pub(super) async fn bootstrap_schema(pool: &PgPool) -> Identity {
    checklist_store_core::migrate(pool, checklist_store_migrations::migrator())
        .await
        .expect("migrate runner test db");
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::initialize(pool, identity, InitialMode::Writable)
        .await
        .expect("initialize installation");
    for month_offset in [0_i32, 1] {
        let part_sql = "SELECT checklist.maintain_event_partition(\
            (date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') + make_interval(months => $3))::date,\
            true, $1, $2, NULL, NULL)";
        sqlx::query(part_sql)
            .bind(identity.server_id)
            .bind(identity.incarnation)
            .bind(month_offset)
            .execute(pool)
            .await
            .expect("ensure event partition");
    }
    identity
}

pub(super) async fn insert_default_statuses(pool: &PgPool, project_id: &str) {
    let sql = "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order,retired,updated_at) \
               SELECT $1,$1||'-s-'||t,1,n,c,o,false,clock_timestamp() \
               FROM unnest($2::text[],$3::text[],$4::text[],$5::bigint[]) AS x(t,n,c,o)";
    let tags = ["q", "a", "d", "c"];
    let names = ["Queued", "In progress", "Done", "Canceled"];
    let cats = ["queued", "active", "done", "canceled"];
    let orders = [1_i64, 2, 3, 4];
    sqlx::query(sql)
        .bind(project_id)
        .bind(&tags[..])
        .bind(&names[..])
        .bind(&cats[..])
        .bind(&orders[..])
        .execute(pool)
        .await
        .expect("seed statuses");
}

pub(super) async fn spawn_loopback_edge(
    identity: Identity,
    registry: Arc<IntegrationProviderRegistry>,
) -> (IntegrationEdgeClient, Handle<SocketAddr>) {
    let key_ring = IntegrationKeyRing::from_single_key(1, [0x77_u8; 32]).expect("key ring");
    let bridge_secret = BridgeSecret::from_bytes(b"runner-test-bridge-secret-32-bytes!!".to_vec())
        .expect("bridge secret");
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    let egress = Arc::new(EgressHttpClient::new(EgressConfig::default()).expect("egress"));
    let service = Arc::new(
        EdgeService::new(EdgeServiceParts {
            server_id: identity.server_id,
            store_incarnation: identity.incarnation,
            key_ring,
            bridge_secret: bridge_secret.clone(),
            registry,
            egress,
            rate_limiter,
            vault: None,
            app_flow_exchangers: BTreeMap::new(),
            internal_ca_pem: None,
        })
        .expect("edge service"),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback edge");
    let addr = listener.local_addr().expect("edge addr");
    let handle = Handle::<SocketAddr>::new();
    let task_handle = handle.clone();
    tokio::spawn(async move {
        let _ = serve_edge(listener, None, service, task_handle).await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut cfg = EdgeClientConfig::new(format!("http://127.0.0.1:{}", addr.port()), bridge_secret);
    cfg.connect_timeout = Duration::from_secs(5);
    cfg.request_timeout = Duration::from_secs(15);
    (
        IntegrationEdgeClient::new(cfg).expect("edge client"),
        handle,
    )
}
