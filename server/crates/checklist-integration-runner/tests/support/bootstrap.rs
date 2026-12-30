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
use checklist_store_core::Identity;
use sqlx::PgPool;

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
