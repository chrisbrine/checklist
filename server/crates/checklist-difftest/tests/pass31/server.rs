//! Ephemeral HTTPS + axum server setup for Pass 31 MCP integration tests.

use super::harness::Faults;
use crate::identity_fixture::Fixture;
use axum::{
    Extension, Json,
    body::Body,
    http::{Extensions, header},
    response::{IntoResponse, Response},
};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::Origin;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use std::{
    io,
    net::TcpListener,
    sync::{Arc, atomic::Ordering},
};
use tokio::task::JoinHandle;

pub(super) async fn spawn_server(
    fixture: &Fixture,
    faults: Arc<Faults>,
) -> (String, String, JoinHandle<()>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://localhost:{}", socket.local_addr().unwrap().port());
    let (tls, ca_pem) = localhost_tls().await;
    let app = pass31_router(fixture, &origin, faults);
    let task = tokio::spawn(async move {
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    (origin, ca_pem, task)
}

async fn localhost_tls() -> (axum_server::tls_rustls::RustlsConfig, String) {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate().unwrap();
    let signed = leaf.signed_by(&leaf_key, &issuer).unwrap();
    let cfg = axum_server::tls_rustls::RustlsConfig::from_pem(
        signed.pem().into_bytes(),
        leaf_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    (cfg, issuer.pem())
}

fn pass31_router(fixture: &Fixture, origin: &str, faults: Arc<Faults>) -> axum::Router {
    let (_, wakes) = tokio::sync::watch::channel(());
    let registry = Registry::new(
        Config {
            objects: None,
            transfer_origin: None,
            origin: Origin::parse(origin).unwrap(),
            key_version: 1,
            cursor_key: [77; 32],
            verifier: [42; 32],
            identity: fixture.service.clone(),
            store: fixture.store.clone(),
            pool: fixture.pool.clone(),
        },
        wakes,
        |_, v| Json(v.clone()).into_response(),
        raw_response,
        |_, _| None,
    );
    let routers = registry.routers();
    routers.ordinary.merge(routers.mcp).layer(Extension(faults))
}

fn raw_response(ext: &Extensions, body: &str) -> Response {
    if let Some(faults) = ext.get::<Arc<Faults>>()
        && faults
            .drop_replies
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
    {
        let stream = futures_util::stream::once(async {
            Err::<String, _>(io::Error::other("injected reply drop after commit"))
        });
        return Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    ([(header::CONTENT_TYPE, "application/json")], body.to_owned()).into_response()
}
