//! Loopback HTTPS route handler for native media intake (`L349`) and still verification (`L337`).
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::identity::{
    Digest, Envelope, PublicKey, Signature, decode_secret, encode_secret,
};
use hyper::body::Bytes;
use serde_json::{Value, json};
use std::collections::HashMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub(super) const PROJECT: &str = "media-test";

#[derive(Default)]
pub(super) struct MediaMock {
    origin: String,
    server: Uuid,
    public: Option<PublicKey>,
    challenge: Option<Envelope>,
    admission: Uuid,
    pub round_state: String,
    pub round_task: Option<String>,
    pub bad_object_id: bool,
    pub fail_second_put: bool,
    pub corrupt_download: bool,
    pub puts: usize,
    uploads: HashMap<String, (String, String, u64)>,
    pub still_bytes: Vec<u8>,
    pub still_mime: String,
    pub still_ref: String,
    still_lease: String,
    pub lease_released: bool,
}

impl MediaMock {
    pub(super) fn new(origin: String, server: Uuid) -> Self {
        Self {
            origin,
            server,
            round_state: "draft".into(),
            round_task: Some("ticket-1".into()),
            still_bytes: b"png-verified-bytes".to_vec(),
            still_mime: "image/png".into(),
            still_ref: Uuid::new_v4().to_string(),
            still_lease: Uuid::new_v4().to_string(),
            ..Default::default()
        }
    }

    pub(super) fn route(
        &mut self,
        parts: hyper::http::request::Parts,
        body: Bytes,
    ) -> Result<(u16, String, Vec<u8>)> {
        let path = parts.uri.path();
        if path == "/v1/service" {
            return ok_json(json!({
                "server_id": self.server, "incarnation": self.server, "authority_epoch": "1"
            }));
        }
        if path.starts_with("/v1/auth/owner/pair/") {
            let v: Value = serde_json::from_slice(&body)?;
            return ok_json(self.pair(path, &v)?);
        }
        if path.starts_with("/transfer/") {
            return self.handle_transfer(path, &parts, &body);
        }
        ensure!(
            parts.headers["authorization"] == format!("Bearer {}", token("access")),
            "auth"
        );
        self.route_authorized(path, &parts.headers, &body)
    }

    fn route_authorized(
        &mut self,
        path: &str,
        headers: &hyper::HeaderMap,
        body: &Bytes,
    ) -> Result<(u16, String, Vec<u8>)> {
        match path {
            "/v1/command-admissions" => {
                self.admission = Uuid::new_v4();
                ok_json(json!({"command_id": self.admission, "command_admission": "media-adm"}))
            }
            "/v1/auth/owner/challenges" => {
                ok_json(self.make_challenge(&serde_json::from_slice(body)?, false)?)
            }
            "/v1/queries/media_round_header" => ok_json(json!({"data": {
                "id": "r-1", "project_id": PROJECT, "state": self.round_state,
                "task": self.round_task.as_ref().map(|id| json!({"id": id}))
            }})),
            "/v1/queries/media_item_get"
            | "/v1/commands/media_original_read"
            | "/v1/commands/media_example_read_release" => self.route_still(path),
            _ => self.route_upload(path, headers, body),
        }
    }

    fn route_still(&mut self, path: &str) -> Result<(u16, String, Vec<u8>)> {
        let sha = Digest::hash(&self.still_bytes).to_string();
        match path {
            "/v1/queries/media_item_get" => ok_json(json!({"data": {
                "id": "i-1", "round_id": "r-1", "project_id": PROJECT, "revision": 2,
                "target": {"id": "t-1"},
                "originals": [{"reference_id": self.still_ref, "object_version": 3, "sha256": sha}]
            }})),
            "/v1/commands/media_original_read" => ok_json(json!({
                "lease_id": self.still_lease, "reference_id": self.still_ref,
                "expires_at": "2030-01-01T00:00:00Z",
                "attachment": {"id": self.still_ref, "size": self.still_bytes.len(), "object_version": 3, "sha256": sha},
                "transfer": {
                    "url": format!("{}/transfer/download?sig=ok", self.origin),
                    "expires_at": "2030-01-01T00:00:00Z",
                    "headers": {"x-checklist-grant": self.still_lease}
                }
            })),
            _ => {
                self.lease_released = true;
                ok_json(json!({"lease_id": self.still_lease, "closed": true, "state": "released"}))
            }
        }
    }

    fn route_upload(
        &mut self,
        path: &str,
        headers: &hyper::HeaderMap,
        body: &Bytes,
    ) -> Result<(u16, String, Vec<u8>)> {
        let prefix = format!("/v1/projects/{PROJECT}/uploads");
        if path == prefix {
            return self.handle_reserve(headers, &serde_json::from_slice(body)?);
        }
        if path.starts_with(&format!("{prefix}/")) && path.ends_with("/commit") {
            return self.handle_commit(path, headers, &serde_json::from_slice(body)?);
        }
        anyhow::bail!("unexpected path {path}")
    }

    fn handle_reserve(
        &mut self,
        h: &hyper::HeaderMap,
        v: &Value,
    ) -> Result<(u16, String, Vec<u8>)> {
        self.verify_signed(h, "upload_reserve", v)?;
        ensure!(v["kind"] == "media", "kind must be media");
        let upload_id = Uuid::new_v4().to_string();
        let object_id = if self.bad_object_id {
            "not-a-uuid".into()
        } else {
            Uuid::new_v4().to_string()
        };
        let sha = v["sha256"].as_str().context("sha")?.to_owned();
        let size = v["size"].as_u64().context("size")?;
        let raw_sha: Vec<u8> = (0..sha.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&sha[i..i + 2], 16))
            .collect::<std::result::Result<_, _>>()?;
        self.uploads
            .insert(upload_id.clone(), (object_id.clone(), sha.clone(), size));
        ok_json(json!({
            "command_id": self.admission, "command_outcome": "succeeded",
            "data": {
                "project_id": PROJECT, "upload_id": upload_id, "object_id": object_id,
                "object_version": 1, "sha256": sha, "size": size,
                "transfer": {
                    "url": format!("{}/transfer/{upload_id}?sig=ok", self.origin),
                    "headers": {
                        "content-length": size.to_string(),
                        "x-amz-checksum-sha256": STANDARD.encode(raw_sha),
                        "x-checklist-grant": upload_id
                    }
                }
            }
        }))
    }

    fn handle_transfer(
        &mut self,
        path: &str,
        parts: &hyper::http::request::Parts,
        body: &Bytes,
    ) -> Result<(u16, String, Vec<u8>)> {
        if parts.method == hyper::Method::GET {
            let mut data = self.still_bytes.clone();
            if self.corrupt_download && !data.is_empty() {
                data[0] ^= 0xff;
            }
            return Ok((200, self.still_mime.clone(), data));
        }
        self.puts += 1;
        if self.fail_second_put && self.puts == 2 {
            return Ok((500, "application/json".into(), b"{}".to_vec()));
        }
        let upload_id = path.strip_prefix("/transfer/").context("upload")?;
        let (_, expected_sha, expected_size) = self.uploads.get(upload_id).context("unknown")?;
        ensure!(
            body.len() as u64 == *expected_size && Digest::hash(body).to_string() == *expected_sha,
            "bad put"
        );
        Ok((200, "application/json".into(), b"{}".to_vec()))
    }

    fn handle_commit(
        &mut self,
        path: &str,
        h: &hyper::HeaderMap,
        v: &Value,
    ) -> Result<(u16, String, Vec<u8>)> {
        self.verify_signed(h, "upload_commit", v)?;
        let upload_id = path.rsplit('/').nth(1).context("upload")?;
        let (object_id, sha, size) = self.uploads.get(upload_id).context("unknown")?.clone();
        ok_json(json!({
            "command_id": self.admission, "command_outcome": "succeeded",
            "data": {"project_id": PROJECT, "state": "published", "object_id": object_id,
                "object_version": 1, "sha256": sha, "size": size}
        }))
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
            "access_token": token("access"), "refresh_token": token("refresh"),
            "expires_in": 600, "issuer_id": "media-dev", "issuer_generation": "1", "audience": "owner"
        }))
    }

    fn make_challenge(&mut self, v: &Value, is_pair: bool) -> Result<Value> {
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

    fn verify_signed(&mut self, h: &hyper::HeaderMap, method: &str, v: &Value) -> Result<()> {
        let e = self.challenge.take().context("challenge")?;
        ensure!(
            e.method == method
                && e.command_id == self.admission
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
}

fn token(kind: &str) -> String {
    format!(
        "owner.{kind}.{}.{}",
        Uuid::from_u128(9),
        encode_secret(&[3; 32])
    )
}

fn ok_json(v: Value) -> Result<(u16, String, Vec<u8>)> {
    Ok((200, "application/json".into(), v.to_string().into_bytes()))
}
