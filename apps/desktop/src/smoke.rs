//! Loopback-only HTTPS fixture. No persistent owner identity or external server is used.
use crate::{auth::Pair, runtime::BOOT};
use anyhow::{Context, Result, ensure};
use checklist_domain::identity::{
    Digest, Envelope, PublicKey, Signature, decode_secret, encode_secret,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

pub const PROJECT: &str = "desktop-smoke";
pub struct Fixture {
    pub origin: String,
    pub roots: String,
    pub pair: Pair,
    pub verified: Arc<AtomicBool>,
    #[cfg(test)]
    pub admissions: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    pub service_fault: Arc<std::sync::atomic::AtomicU8>,
}

struct Mock {
    origin: String,
    server: Uuid,
    admission: Uuid,
    public: Option<PublicKey>,
    challenge: Option<Envelope>,
    verified: Arc<AtomicBool>,
    #[cfg(test)]
    admissions: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    service_fault: Arc<std::sync::atomic::AtomicU8>,
}

pub async fn launch(server: Option<&str>) -> Result<Fixture> {
    let port = match server {
        Some(s) => {
            let url = reqwest::Url::parse(s)?;
            ensure!(
                url.host_str() == Some("127.0.0.1") && url.path() == "/" && url.scheme() == "https",
                "smoke requires https://127.0.0.1:PORT"
            );
            url.port().context("specify a loopback port")?
        }
        None => 0,
    };
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let origin = format!("https://{}", listener.local_addr()?);
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])?;
    let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key.into())?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let verified = Arc::new(AtomicBool::new(false));
    let pair = Pair {
        server_id: Uuid::new_v4(),
        approval: Uuid::new_v4(),
        code: encode_secret(&[9; 32]).into(),
    };
    #[cfg(test)]
    let admissions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    #[cfg(test)]
    let service_fault = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let mock = Arc::new(Mutex::new(Mock {
        #[cfg(test)]
        service_fault: service_fault.clone(),
        #[cfg(test)]
        admissions: admissions.clone(),
        origin: origin.clone(),
        server: pair.server_id,
        admission: Uuid::new_v4(),
        public: None,
        challenge: None,
        verified: verified.clone(),
    }));
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, acceptor.clone(), mock.clone()));
        }
    });
    Ok(Fixture {
        #[cfg(test)]
        service_fault,
        #[cfg(test)]
        admissions,
        origin,
        roots: cert.pem(),
        pair,
        verified,
    })
}

mod server;
use server::serve;

fn token(kind: &str) -> String {
    format!(
        "owner.{kind}.{}.{}",
        Uuid::from_u128(7),
        encode_secret(&[5; 32])
    )
}

impl Mock {
    fn route(&mut self, req: hyper::http::request::Parts, v: Value) -> Result<Option<Value>> {
        let path = req.uri.path();
        if path == "/v1/service" {
            let identity = json!({
                "server_id": self.server, "incarnation": self.server, "authority_epoch": 1,
                "version": "0.1.0", "transfer_origin": self.origin,
                "capabilities": ["command_admissions", "events", "mcp", "owner_reauth", "presigned_transfers"],
                "busy_periods": {"active": [], "recent": []},
                "native_reply_listener": {"state":"disabled","claude_relay":"stopped","codex_queue_relay":"off"}
            });
            #[cfg(test)]
            let identity = match self.service_fault.load(Ordering::Acquire) {
                1 => json!({"incomplete": true}),
                2 => {
                    let mut changed = identity;
                    changed["incarnation"] = json!(Uuid::new_v4());
                    changed
                }
                _ => identity,
            };
            return Ok(Some(json!({"data": identity})));
        }
        if path.starts_with("/v1/auth/owner/pair/") {
            return self.pair(path, &v).map(Some);
        }
        self.authorized(req, v)
    }

    fn events(headers: &hyper::HeaderMap) -> Result<Option<Value>> {
        ensure!(
            headers
                .get("last-event-id")
                .is_none_or(|id| id != "revoked"),
            "revoked"
        );
        Ok(None)
    }

    fn authorized(&mut self, req: hyper::http::request::Parts, v: Value) -> Result<Option<Value>> {
        let path = req.uri.path();
        ensure!(
            req.headers["authorization"] == format!("Bearer {}", token("access")),
            "missing owner"
        );
        #[cfg(test)]
        if Self::host_path(path)
            && !matches!(
                path,
                "/v1/auth/owner/challenges" | "/v1/commands/task_create"
            )
        {
            return self.host_request(path, req.headers, &v).map(Some);
        }
        self.authorized_route(path, req.headers, v)
    }

    fn authorized_route(
        &mut self,
        path: &str,
        headers: hyper::HeaderMap,
        v: Value,
    ) -> Result<Option<Value>> {
        let reply = match path {
            BOOT | "/v1/projects" => {
                json!({"data":{"projects":[{"id":PROJECT,"name":"Native smoke","archived":false}]},
                "event_cursor":"smoke"})
            }
            // A fresh owner window opens Overview. Both visible reads must
            // decode successfully before quiet startup can report Connected.
            "/v1/owner/web/v1/workspace/overview" => json!({"data":{
                "schema_version":1,"workspace_version":1,"surface":"overview",
                "groups":{"recent_reviews":{"rows":[],"total":"0","has_more":false,
                    "previous_cursor":null,"next_cursor":null}}
            }}),
            "/v1/owner/web/v1/workspace/overview/summary" => {
                json!({"data":{"schema_version":1,"tickets_page":{
                    "tickets_available":true,"requests_available":true,"matched_count":"0","tasks":[],
                    "overview_request_count":"0","overview_requests":[],
                    "has_more":false,"previous_cursor":null,"next_cursor":null
                }}})
            }
            "/v1/command-admissions" => {
                #[cfg(test)]
                self.admissions.fetch_add(1, Ordering::Release);
                json!({"command_id":self.admission,"command_admission":"smoke-admission"})
            }
            "/v1/auth/owner/challenges" => self.issue(&v, false)?,
            "/v1/commands/task_create" => self.write(headers, &v, "task_create")?,
            "/v1/integrations/credentials/stage" => self.stage(&headers, &v)?,
            "/v1/events" => return Self::events(&headers),
            _ => json!({"data":{"items":[],"has_more":false}}),
        };
        Ok(Some(reply))
    }

    fn stage(&mut self, headers: &hyper::HeaderMap, v: &Value) -> Result<Value> {
        let e = self.challenge.take().context("missing challenge")?;
        self.verify(&e, headers["checklist-signature"].to_str()?)?;
        ensure!(
            e.payload_sha256 == Digest::command_payload("integration_credential_stage", None, v)?,
            "wrong digest"
        );
        ensure!(v["provider_id"] == "github", "stage refused");
        Ok(json!({"data":{"credential_handle":"one-use"}}))
    }

    fn pair(&mut self, path: &str, v: &Value) -> Result<Value> {
        if path.ends_with("/challenge") {
            let bytes = decode_secret::<65>(v["public_key"].as_str().context("public key")?)?;
            self.public = Some(PublicKey::from_sec1(&bytes)?);
            let mut result = self.issue(v, true)?;
            result["approval_id"] = v["approval_id"].clone();
            return Ok(result);
        }
        let mut proof = self.challenge.take().context("pair challenge")?;
        proof.command_id = serde_json::from_value(v["command_id"].clone())?;
        self.verify(
            &proof,
            v["signature"].as_str().context("missing pair signature")?,
        )?;
        Ok(
            json!({"access_token":token("access"),"refresh_token":token("refresh"),"expires_in":600,
            "issuer_id":"smoke-device","issuer_generation":"1","audience":"owner"}),
        )
    }

    fn issue(&mut self, v: &Value, pair: bool) -> Result<Value> {
        let expires = OffsetDateTime::now_utc() + time::Duration::seconds(90);
        let mut proof = json!({"v":1,"purpose":"owner_command","server_id":self.server,"incarnation":self.server,
            "origin":self.origin,"issuer_id":"smoke-device","issuer_generation":"1","challenge_id":Uuid::new_v4(),
            "challenge_nonce":encode_secret(&[2;32]),"expires_at":expires.format(&Rfc3339)?,"method":v["method"],
            "project_id":v["project_id"],"command_id":v["command_id"],"payload_sha256":v["payload_sha256"]});
        if pair {
            proof["purpose"] = json!("owner_pair");
            proof["method"] = json!("POST /v1/auth/owner/pair/finish");
            proof["command_id"] = json!(Uuid::nil());
            proof["payload_sha256"] = json!(Digest::canonical(v)?);
        }
        self.challenge = Some(serde_json::from_value(proof.clone())?);
        Ok(proof)
    }

    fn verify(&self, e: &Envelope, sig: &str) -> Result<()> {
        self.public
            .as_ref()
            .context("missing device key")?
            .verify(e, &Signature::parse(sig)?)?;
        Ok(())
    }

    fn write(&mut self, h: hyper::HeaderMap, v: &Value, method: &str) -> Result<Value> {
        let e = self.challenge.take().context("missing owner challenge")?;
        ensure!(
            e.purpose == "owner_command" && e.method == method && e.command_id == self.admission,
            "wrong command"
        );
        ensure!(
            e.project_id.as_deref() == Some(PROJECT) && v["project_id"] == PROJECT,
            "wrong project"
        );
        ensure!(
            h["checklist-command-admission"] == "smoke-admission"
                && h["checklist-command-id"] == self.admission.to_string(),
            "wrong admission"
        );
        ensure!(
            h["checklist-challenge-id"] == e.challenge_id.to_string()
                && h["checklist-device-id"] == e.issuer_id,
            "wrong device"
        );
        let mut args = v.clone();
        args.as_object_mut().context("object")?.remove("project_id");
        ensure!(
            e.payload_sha256 == Digest::command_payload(&e.method, Some(PROJECT), &args)?,
            "wrong digest"
        );
        self.verify(&e, h["checklist-signature"].to_str()?)?;
        self.verified.store(true, Ordering::Release);
        Ok(
            json!({"command_id":self.admission,"command_outcome":"succeeded",
            "data":{"project_id":PROJECT,"id":"smoke-ticket","title":v["title"]}}),
        )
    }
}

#[cfg(test)]
mod owner;
#[cfg(test)]
mod reference;
