//! Shared loopback HTTPS, one-off CA TLS, protected production registry, and transfer-admission
//! wait helpers for integration suites.

use crate::{
    identity::{Fixture, RECOVERY_TEST_KEY},
    s3_stub::ObjectStack,
};
use axum::{Json, http::header, response::IntoResponse};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, ObjectServices, Registry};
use checklist_domain::identity::Origin;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use std::{
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, task::JoinHandle};
use uuid::Uuid;

/// Build a one-off CA and `localhost` leaf certificate so clients verify TLS against a pinned root.
pub async fn make_tls() -> (String, RustlsConfig) {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate().unwrap();
    let signed = leaf.signed_by(&key, &issuer).unwrap();
    let tls = RustlsConfig::from_pem(signed.pem().into_bytes(), key.serialize_pem().into_bytes())
        .await
        .unwrap();
    (issuer.pem(), tls)
}

/// Serve the production registry (protected MCP + ordinary routes) with ObjectStack over loopback HTTPS.
pub async fn spawn_https(
    fixture: &Fixture,
    objects: &ObjectStack,
    tls: RustlsConfig,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback HTTPS port");
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().expect("local loopback addr").port()
    );
    let object_services = ObjectServices {
        objects: objects.services.objects.clone(),
        media: objects.services.media.clone(),
        maintenance: objects.services.maintenance.clone(),
    };
    let config = Config {
        pool: fixture.pool.clone(),
        store: fixture.store.clone(),
        identity: fixture.service.clone(),
        verifier: *RECOVERY_TEST_KEY,
        cursor_key: [36; 32],
        key_version: 1,
        origin: Origin::parse(&origin).expect("parse loopback origin"),
        transfer_origin: Some(objects.transfer_origin.clone()),
        objects: Some(object_services),
    };
    let registry = Registry::new(
        config,
        tokio::sync::watch::channel(()).1,
        |_, value| Json(value.clone()).into_response(),
        |_, raw| ([(header::CONTENT_TYPE, "application/json")], raw.to_owned()).into_response(),
        |ext, bytes| {
            ext.get::<Arc<Semaphore>>()?
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    );
    let routes = registry.routers();
    let app = registry
        .protect_mcp(routes.mcp)
        .merge(routes.ordinary)
        .layer(axum::Extension(Arc::new(Semaphore::new(BOUNDED_RAW_BYTES))));
    let handle = tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(listener, tls)
            .expect("rustls server")
            .serve(app.into_make_service())
            .await;
    });
    (origin, handle)
}

/// Build a minimal `Registry` `Config` with no object storage or transfer origin.
pub fn minimal_config(
    fixture: &Fixture,
    origin: &str,
    cursor_key: [u8; 32],
    verifier: [u8; 32],
) -> Config {
    Config {
        objects: None,
        transfer_origin: None,
        origin: Origin::parse(origin).unwrap(),
        key_version: 1,
        cursor_key,
        verifier,
        identity: fixture.service.clone(),
        store: fixture.store.clone(),
        pool: fixture.pool.clone(),
    }
}

/// Serve a minimal ephemeral HTTPS + axum registry (ordinary + MCP routes, no objects).
pub async fn start_minimal_https(fixture: &Fixture) -> (String, String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let (ca_pem, tls) = make_tls().await;
    let (_, wakes) = tokio::sync::watch::channel(());
    let registry = Registry::new(
        minimal_config(fixture, &origin, [32; 32], [64; 32]),
        wakes,
        |_, value| Json(value.clone()).into_response(),
        |_, body| {
            (
                [(header::CONTENT_TYPE, "application/json")],
                body.to_owned(),
            )
                .into_response()
        },
        |_, _| None,
    );
    let routers = registry.routers();
    let app = routers.ordinary.merge(routers.mcp);
    let handle = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    (origin, ca_pem, handle)
}

/// Loopback-only HTTP client with no proxy and a 10-second timeout.
pub fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("loopback reqwest client")
}

/// Wait until the transfer edge closes its open admission row for `upload_id`.
pub async fn wait_transfer_closed(pool: &sqlx::PgPool, upload_id: Uuid) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let open: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
             JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp())",
        )
        .bind(upload_id)
        .fetch_one(pool)
        .await
        .unwrap();
        if !open {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("transfer admission for {upload_id} did not close in time");
}
