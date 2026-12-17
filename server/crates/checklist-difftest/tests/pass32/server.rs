//! Minimal ephemeral HTTPS + axum server for Pass 32 MCP messaging integration tests.

use crate::identity_fixture::Fixture;
use axum::{Json, http::header, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::Origin;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use std::net::TcpListener;
use tokio::task::JoinHandle;

pub(super) async fn start(fixture: &Fixture) -> (String, String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate().unwrap();
    let signed = leaf.signed_by(&key, &issuer).unwrap();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        signed.pem().into_bytes(),
        key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    let (_, wakes) = tokio::sync::watch::channel(());
    let registry = Registry::new(
        Config {
            objects: None,
            transfer_origin: None,
            origin: Origin::parse(&origin).unwrap(),
            key_version: 1,
            cursor_key: [32; 32],
            verifier: [64; 32],
            identity: fixture.service.clone(),
            store: fixture.store.clone(),
            pool: fixture.pool.clone(),
        },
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
    (origin, issuer.pem(), handle)
}
