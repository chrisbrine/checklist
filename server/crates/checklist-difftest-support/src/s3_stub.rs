#[path = "s3_stub_http.rs"]
mod http;

use axum::Router;
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::ObjectServices;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    s3,
    versions::Objects,
};
use checklist_store_core::Identity;
use checklist_store_media_service::media_intake::MediaObjects;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use http::{StoreMap, handle_s3};
use sqlx::{ConnectOptions, PgPool};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const MANAGED_BUCKET: &str = "effort-managed";
const EXPORTS_BUCKET: &str = "effort-exports";
const REGION: &str = "us-east-1";
const ACCESS_KEY: &str = "effort-s3-key";
const SECRET_KEY: &str = "effort-s3-secret";

pub struct ObjectStack {
    pub services: ObjectServices,
    pub transfer_origin: String,
    s3_task: JoinHandle<()>,
    edge_task: JoinHandle<()>,
}

impl Drop for ObjectStack {
    fn drop(&mut self) {
        self.edge_task.abort();
        self.s3_task.abort();
    }
}

impl ObjectStack {
    pub async fn start(pool: &PgPool, identity: Identity, edge_tls: &RustlsConfig) -> Self {
        let (s3_addr, s3_task) = start_s3_stub().await;
        let buckets = BucketNames::new(MANAGED_BUCKET, EXPORTS_BUCKET).expect("bucket names");
        let (transfer_origin, edge_task) =
            start_edge(pool, identity, s3_addr, buckets.clone(), edge_tls).await;
        let s3_url = format!("http://{s3_addr}");
        let services = build_services(pool, &s3_url, &transfer_origin, buckets);
        Self {
            services,
            transfer_origin,
            s3_task,
            edge_task,
        }
    }
}

async fn start_s3_stub() -> (SocketAddr, JoinHandle<()>) {
    let store: StoreMap = Arc::new(Mutex::new(HashMap::new()));
    let app = Router::new().fallback(handle_s3).with_state(store);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind S3 stub");
    let addr = listener.local_addr().expect("S3 stub addr");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, task)
}

async fn start_edge(
    pool: &PgPool,
    identity: Identity,
    s3_addr: SocketAddr,
    buckets: BucketNames,
    edge_tls: &RustlsConfig,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind edge");
    let port = listener.local_addr().expect("edge addr").port();
    let origin = format!("https://localhost:{port}");
    let mut tls = edge_tls.get_inner().as_ref().clone();
    tls.alpn_protocols.clear();
    let dsn = pool.connect_options().to_url_lossy();
    let authority =
        Authority::connect(dsn.as_str(), identity.server_id, identity.incarnation, None)
            .await
            .expect("edge authority connect");
    let edge = Arc::new(
        Edge::new(authority, s3_addr, &origin, buckets, tls).expect("create transfer edge"),
    );
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            edge.accept(socket);
        }
    });
    (origin, task)
}

fn build_services(
    pool: &PgPool,
    s3_url: &str,
    transfer_origin: &str,
    buckets: BucketNames,
) -> ObjectServices {
    let maintenance = Arc::new(
        Maintenance::new(
            MaintenanceEndpoint {
                url: s3_url,
                region: REGION,
                key: ACCESS_KEY,
                secret: SECRET_KEY,
                ca: None,
            },
            buckets.clone(),
            pool.clone(),
        )
        .expect("maintenance client"),
    );
    let signer = Signer::new(
        transfer_origin,
        REGION,
        ACCESS_KEY,
        SECRET_KEY,
        buckets.clone(),
    )
    .expect("transfer signer");
    let bucket = s3::connect(s3_url, REGION, buckets.managed(), ACCESS_KEY, SECRET_KEY)
        .expect("media s3 bucket");
    let media = Arc::new(MediaObjects::new(
        maintenance.clone(),
        bucket,
        buckets.clone(),
        Some(signer.clone()),
    ));
    let objects = Arc::new(Objects::new(buckets, (*maintenance).clone(), Some(signer)));
    ObjectServices {
        objects,
        media,
        maintenance,
    }
}
