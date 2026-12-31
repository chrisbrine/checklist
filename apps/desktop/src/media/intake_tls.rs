//! Shared loopback HTTPS listener and owner-auth helper for media tests (`L349`/`L337`/`L347`).
use super::intake_fixture::{MediaMock, PROJECT};
use crate::{auth, tests::storage};
use anyhow::{Context, Result, ensure};
use checklist_domain::identity::{
    Digest, Envelope, PublicKey, Signature, decode_secret, encode_secret,
};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

pub(super) struct MockAuth {
    origin: String,
    server: Uuid,
    public: Option<PublicKey>,
    challenge: Option<Envelope>,
    pub admission: Uuid,
    pub admissions_called: usize,
}

impl MockAuth {
    pub(super) fn new(origin: String, server: Uuid) -> Self {
        Self {
            origin,
            server,
            public: None,
            challenge: None,
            admission: Uuid::nil(),
            admissions_called: 0,
        }
    }

    pub(super) fn origin(&self) -> &str {
        &self.origin
    }

    pub(super) fn common(
        &mut self,
        parts: &hyper::http::request::Parts,
        body: &Bytes,
    ) -> Result<Option<(u16, String, Vec<u8>)>> {
        let path = parts.uri.path();
        if path == "/v1/service" {
            return Ok(Some(ok_json(json!({
                "server_id": self.server, "incarnation": self.server, "authority_epoch": "1"
            }))?));
        }
        if path.starts_with("/v1/auth/owner/pair/") {
            let v: Value = serde_json::from_slice(body)?;
            return Ok(Some(ok_json(self.pair(path, &v)?)?));
        }
        Ok(None)
    }

    pub(super) fn authorized_common(
        &mut self,
        parts: &hyper::http::request::Parts,
        body: &Bytes,
    ) -> Result<Option<(u16, String, Vec<u8>)>> {
        self.check_bearer(&parts.headers)?;
        match parts.uri.path() {
            "/v1/command-admissions" => {
                self.admissions_called += 1;
                self.admission = Uuid::new_v4();
                Ok(Some(ok_json(
                    json!({"command_id": self.admission, "command_admission": "media-adm"}),
                )?))
            }
            "/v1/auth/owner/challenges" => Ok(Some(ok_json(
                self.make_challenge(&serde_json::from_slice(body)?, false)?,
            )?)),
            _ => Ok(None),
        }
    }

    pub(super) fn handle_owner_auth(
        &mut self,
        parts: &hyper::http::request::Parts,
        body: &Bytes,
    ) -> Result<Option<(u16, String, Vec<u8>)>> {
        if let Some(reply) = self.common(parts, body)? {
            return Ok(Some(reply));
        }
        self.authorized_common(parts, body)
    }

    pub(super) fn check_bearer(&self, headers: &hyper::HeaderMap) -> Result<()> {
        ensure!(
            headers["authorization"] == format!("Bearer {}", mock_token("access")),
            "auth"
        );
        Ok(())
    }

    pub(super) fn make_challenge(&mut self, v: &Value, is_pair: bool) -> Result<Value> {
        let expires = (OffsetDateTime::now_utc() + time::Duration::seconds(90)).format(&Rfc3339)?;
        let (purpose, method, cmd, digest) = if is_pair {
            (
                "owner_pair",
                Value::String("POST /v1/auth/owner/pair/finish".into()),
                json!(Uuid::nil()),
                json!(Digest::canonical(v)?),
            )
        } else {
            (
                "owner_command",
                v["method"].clone(),
                v["command_id"].clone(),
                v["payload_sha256"].clone(),
            )
        };
        let envelope = json!({
            "v": 1, "purpose": purpose, "server_id": self.server, "incarnation": self.server,
            "origin": self.origin, "issuer_id": "media-dev", "issuer_generation": "1",
            "challenge_id": Uuid::new_v4(), "challenge_nonce": encode_secret(&[2; 32]),
            "expires_at": expires, "method": method, "project_id": v["project_id"],
            "command_id": cmd, "payload_sha256": digest
        });
        self.challenge = Some(serde_json::from_value(envelope.clone())?);
        Ok(envelope)
    }

    pub(super) fn verify_signed(
        &mut self,
        h: &hyper::HeaderMap,
        method: &str,
        command_id: Uuid,
        v: &Value,
    ) -> Result<()> {
        let e = self.challenge.take().context("challenge")?;
        ensure!(
            e.method == method
                && e.command_id == command_id
                && e.project_id.as_deref() == Some(PROJECT)
                && v["project_id"] == PROJECT
        );
        let mut unsigned = v.clone();
        unsigned
            .as_object_mut()
            .context("object")?
            .remove("project_id");
        ensure!(e.payload_sha256 == Digest::command_payload(method, Some(PROJECT), &unsigned)?);
        self.public
            .as_ref()
            .unwrap()
            .verify(&e, &Signature::parse(h["checklist-signature"].to_str()?)?)?;
        Ok(())
    }

    fn pair(&mut self, path: &str, v: &Value) -> Result<Value> {
        if path.ends_with("/challenge") {
            let key_str = v["public_key"].as_str().context("pk")?;
            self.public = Some(PublicKey::from_sec1(&decode_secret::<65>(key_str)?)?);
            let mut body = self.make_challenge(v, true)?;
            body["approval_id"] = v["approval_id"].clone();
            return Ok(body);
        }
        let mut envelope = self.challenge.take().context("pair")?;
        envelope.command_id = serde_json::from_value(v["command_id"].clone())?;
        let sig = Signature::parse(v["signature"].as_str().context("sig")?)?;
        self.public
            .as_ref()
            .context("pk")?
            .verify(&envelope, &sig)?;
        Ok(json!({
            "access_token": mock_token("access"), "refresh_token": mock_token("refresh"),
            "expires_in": 600, "issuer_id": "media-dev", "issuer_generation": "1", "audience": "owner"
        }))
    }
}

pub(super) fn mock_token(kind: &str) -> String {
    format!(
        "owner.{kind}.{}.{}",
        Uuid::from_u128(9),
        encode_secret(&[3; 32])
    )
}

pub(super) fn ok_json(v: Value) -> Result<(u16, String, Vec<u8>)> {
    Ok((200, "application/json".into(), v.to_string().into_bytes()))
}

pub(super) async fn spawn_fixture() -> (auth::Session, Arc<Mutex<MediaMock>>) {
    spawn_mock(MediaMock::new, |m, parts, body| m.route(parts, body)).await
}

pub(super) async fn spawn_mock<T, Build, Route>(
    build: Build,
    route: Route,
) -> (auth::Session, Arc<Mutex<T>>)
where
    T: Send + 'static,
    Build: FnOnce(String, Uuid) -> T,
    Route: Fn(&mut T, hyper::http::request::Parts, Bytes) -> Result<(u16, String, Vec<u8>)>
        + Send
        + Sync
        + Copy
        + 'static,
{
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
    let mock = Arc::new(Mutex::new(build(origin.clone(), server)));
    let shared = mock.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve_http(socket, acceptor.clone(), shared.clone(), route));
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

async fn serve_http<T, Route>(
    socket: tokio::net::TcpStream,
    acceptor: TlsAcceptor,
    mock: Arc<Mutex<T>>,
    route: Route,
) where
    T: Send + 'static,
    Route: Fn(&mut T, hyper::http::request::Parts, Bytes) -> Result<(u16, String, Vec<u8>)>
        + Send
        + Sync
        + Copy
        + 'static,
{
    use http_body_util::{BodyExt, Full, Limited};
    let Ok(tls) = acceptor.accept(socket).await else {
        return;
    };
    let svc =
        hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
            let mock = mock.clone();
            async move {
                let (parts, body) = req.into_parts();
                let bytes = Limited::new(body, 1024 * 1024)
                    .collect()
                    .await
                    .ok()
                    .map(|b| b.to_bytes())
                    .unwrap_or_default();
                let (status, mime, out) = route(&mut mock.lock().unwrap(), parts, bytes)
                    .unwrap_or((403, "application/json".into(), b"{}".to_vec()));
                Ok::<_, Infallible>(
                    hyper::Response::builder()
                        .status(status)
                        .header("Content-Type", mime)
                        .body(Full::new(Bytes::from(out)))
                        .unwrap(),
                )
            }
        });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(tls), svc)
        .await;
}
