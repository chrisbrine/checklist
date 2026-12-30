//! Minimal loopback HTTPS listener for media intake and original-verification tests.
use super::intake_fixture::MediaMock;
use crate::{auth, tests::storage};
use checklist_domain::identity::encode_secret;
use hyper_util::rt::TokioIo;
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

pub(super) async fn spawn_fixture() -> (auth::Session, Arc<Mutex<MediaMock>>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let cert_key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let der_key = PrivatePkcs8KeyDer::from(cert_key.signing_key.serialize_der());
    let tls_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_key.cert.der().clone()], der_key.into())
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let server = Uuid::new_v4();
    let mock = Arc::new(Mutex::new(MediaMock::new(origin.clone(), server)));
    let shared = mock.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve_http(socket, acceptor.clone(), shared.clone()));
        }
    });
    let (state, keys) = storage::create(storage::profile(), &origin);
    let mut session = auth::Session::new(state, Arc::new(keys), Some(cert_key.cert.pem())).unwrap();
    let pair = auth::Pair {
        server_id: server,
        approval: Uuid::new_v4(),
        code: encode_secret(&[4; 32]).into(),
    };
    session.connect(Some(pair)).await.unwrap();
    (session, mock)
}

async fn serve_http(
    socket: tokio::net::TcpStream,
    acceptor: TlsAcceptor,
    mock: Arc<Mutex<MediaMock>>,
) {
    use http_body_util::{BodyExt, Full, Limited};
    let Ok(tls) = acceptor.accept(socket).await else {
        return;
    };
    let svc = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        let mock = mock.clone();
        async move {
            let (parts, body) = req.into_parts();
            let bytes = Limited::new(body, 1024 * 1024)
                .collect()
                .await
                .ok()
                .map(|b| b.to_bytes())
                .unwrap_or_default();
            let (status, mime, out) = mock.lock().unwrap().route(parts, bytes).unwrap_or((
                403,
                "application/json".into(),
                b"{}".to_vec(),
            ));
            Ok::<_, Infallible>(
                hyper::Response::builder()
                    .status(status)
                    .header("Content-Type", mime)
                    .body(Full::new(hyper::body::Bytes::from(out)))
                    .unwrap(),
            )
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(tls), svc)
        .await;
}
