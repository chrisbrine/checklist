//! Ephemeral HTTPS server with real transient-byte semaphore reservation for CL-719 tests.

use checklist_difftest_support::identity::Fixture;
use axum::{Extension, Json, http::Extensions, http::header, response::IntoResponse};
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, Registry};
use checklist_domain::identity::Origin;
use std::net::TcpListener;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

fn reserve_bytes(ext: &Extensions, bytes: usize) -> Option<OwnedSemaphorePermit> {
    let permit_count = u32::try_from(bytes).ok()?;
    let sem = ext.get::<Arc<Semaphore>>()?.clone();
    sem.try_acquire_many_owned(permit_count).ok()
}

pub(super) async fn start(fixture: &Fixture) -> (String, String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let origin = format!("https://localhost:{port}");
    let (pem_roots, tls) = checklist_difftest_support::https::make_tls().await;
    let config = Config {
        pool: fixture.pool.clone(),
        store: fixture.store.clone(),
        identity: fixture.service.clone(),
        origin: Origin::parse(&origin).expect("origin"),
        key_version: 1,
        cursor_key: [32; 32],
        verifier: [64; 32],
        objects: None,
        transfer_origin: None,
    };
    let json_raw = |_: &Extensions, body: String| ([(header::CONTENT_TYPE, "application/json")], body).into_response();
    let registry = Registry::new(config, tokio::sync::watch::channel(()).1, |_, v| Json(v.clone()).into_response(), json_raw, reserve_bytes);
    let routers = registry.routers();
    let app = routers
        .ordinary
        .merge(routers.mcp)
        .layer(Extension(Arc::new(Semaphore::new(BOUNDED_RAW_BYTES))));
    let handle = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .expect("rustls server")
            .serve(app.into_make_service())
            .await
            .expect("serve");
    });
    (origin, pem_roots, handle)
}
