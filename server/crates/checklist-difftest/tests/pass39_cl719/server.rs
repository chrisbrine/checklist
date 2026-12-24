//! Ephemeral HTTPS server with real transient-byte semaphore reservation for CL-719 tests.

use crate::identity_fixture::Fixture;
use axum::{Extension, Json, http::Extensions, http::header, response::IntoResponse};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, Registry};
use checklist_domain::identity::Origin;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use std::net::TcpListener;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

fn reserve_bytes(ext: &Extensions, bytes: usize) -> Option<OwnedSemaphorePermit> {
    let permit_count = u32::try_from(bytes).ok()?;
    let sem = ext.get::<Arc<Semaphore>>()?.clone();
    sem.try_acquire_many_owned(permit_count).ok()
}

async fn localhost_tls() -> (RustlsConfig, String) {
    let ca_key = KeyPair::generate().expect("ca key");
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca_params, ca_key).expect("ca cert");
    let leaf_key = KeyPair::generate().expect("leaf key");
    let mut leaf_params = CertificateParams::new(vec!["localhost".into()]).expect("leaf params");
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = leaf_params.signed_by(&leaf_key, &ca).expect("leaf cert");
    let tls = RustlsConfig::from_pem(
        cert.pem().into_bytes(),
        leaf_key.serialize_pem().into_bytes(),
    )
    .await
    .expect("rustls config");
    (tls, ca.pem())
}

pub(super) async fn start(fixture: &Fixture) -> (String, String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let origin = format!("https://localhost:{port}");
    let (tls, pem_roots) = localhost_tls().await;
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
    let registry = Registry::new(
        config,
        tokio::sync::watch::channel(()).1,
        |_, value| Json(value.clone()).into_response(),
        |_, body| {
            (
                [(header::CONTENT_TYPE, "application/json")],
                body.to_owned(),
            )
                .into_response()
        },
        reserve_bytes,
    );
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
