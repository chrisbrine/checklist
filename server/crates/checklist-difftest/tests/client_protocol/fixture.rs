use axum::{Router, body::Body, http::header, response::Response};
use checklist_client::{
    commands::{Server, Session, encode_secret},
    transport::Trust,
};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use std::net::TcpListener;
use tokio::task::JoinHandle;

pub(super) struct Tls {
    pub origin: String,
    pub roots: String,
    task: JoinHandle<()>,
}

impl Tls {
    pub(super) async fn spawn(routes: impl FnOnce(&str) -> Router) -> Self {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            cert.pem().into_bytes(),
            key.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("https://localhost:{}", socket.local_addr().unwrap().port());
        let app = routes(&origin);
        let task = tokio::spawn(async move {
            axum_server::from_tcp_rustls(socket, tls)
                .unwrap()
                .serve(app.into_make_service())
                .await
                .unwrap();
        });
        Self {
            origin,
            roots: ca.pem(),
            task,
        }
    }

    pub(super) fn server(&self) -> Server {
        Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap()
    }

    pub(super) fn session(&self) -> Session {
        self.server()
            .session(&self.origin, &token("agent", "access", 1))
            .unwrap()
    }
}

impl Drop for Tls {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn token(audience: &str, kind: &str, tag: u8) -> String {
    format!(
        "{audience}.{kind}.{}.{}",
        uuid::Uuid::new_v4(),
        encode_secret(&[tag; 32])
    )
}

pub(super) fn event_stream(bytes: &'static str) -> Response {
    // Emit one byte at a time so framing details cannot rely on HTTP chunks.
    let parts = futures_util::stream::iter(
        bytes
            .as_bytes()
            .iter()
            .map(|byte| Ok::<_, std::io::Error>(vec![*byte])),
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .body(Body::from_stream(parts))
        .unwrap()
}
