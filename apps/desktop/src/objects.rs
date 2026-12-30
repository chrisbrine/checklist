mod download;
use crate::{auth::Session, runtime::check_public};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_client_transport::{http::send, object};
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::Digest;
use reqwest::{Method, Request, RequestBuilder};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Default)]
pub struct Objects {
    grants: HashMap<String, (String, Value)>,
    media: crate::media::MediaHub,
}

impl Objects {
    pub fn with_media(media: crate::media::MediaHub) -> Self {
        Self {
            grants: HashMap::new(),
            media,
        }
    }
    pub fn project(
        &mut self,
        mut reply: TransportReply,
        project: Option<&str>,
    ) -> Result<TransportReply> {
        let mut body: Value =
            serde_json::from_str(reply.body.as_deref().context("missing transfer reply")?)?;
        let field = if body["data"]["transfer"].is_object() {
            "data"
        } else {
            "result"
        };
        if !body[field]["transfer"].is_object() {
            return Ok(reply);
        }
        let selector = project
            .and_then(checklist_wire::browser_selector::encode)
            .context("missing project")?;
        let result = &mut body[field];
        let upload = result["upload_id"].as_str().context("missing upload ID")?;
        ensure!(
            checklist_wire::browser_write::canonical_command_id(upload),
            "invalid upload ID"
        );
        let path = format!("/v1/web/projects/{selector}/uploads/{upload}");
        let raw = result["transfer"].take();
        let token = Uuid::new_v4().to_string();
        self.grants.retain(|_, (old, _)| *old != path);
        ensure!(self.grants.len() < 32, "too many pending uploads");
        result["transfer"] = json!({"method":"PUT","path":path,"upload_token":token,
            "expires_at":raw["expires_at"],"size":raw["headers"]["content-length"]});
        self.grants.insert(token, (path, raw));
        reply.body = Some(body.to_string());
        Ok(reply)
    }

    fn upload(&mut self, session: &Session, request: Request) -> Result<RequestBuilder> {
        let token = request
            .headers()
            .get("x-checklist-upload-token")
            .context("missing handle")?
            .to_str()?;
        let (path, grant) = self.grants.remove(token).context("unknown handle")?;
        ensure!(request.url().path() == path, "upload scope mismatch");
        let bytes = request
            .body()
            .and_then(|b| b.as_bytes())
            .context("missing upload bytes")?;
        let url = object::signed_url(&grant["url"], |_| false).context("invalid transfer URL")?;
        ensure!(
            session.transport.config().allows_transfer_origin(&url),
            "unknown transfer origin"
        );
        let builder = object::upload(
            &session.clients.object,
            &grant,
            bytes.len() as u64,
            Digest::hash(bytes),
            |_| false,
        )?;
        Ok(builder.body(bytes.to_vec()))
    }

    pub async fn send(&mut self, session: &Session, request: Request) -> Result<Value> {
        let upload = request.method() == Method::PUT;
        if !upload && request.url().path().starts_with("/v1/web/projects/") {
            return download::managed(session, &request, &self.media).await;
        }
        let size = request
            .body()
            .and_then(|b| b.as_bytes())
            .map_or(0, <[u8]>::len);
        let id = request
            .url()
            .path()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let builder = if upload {
            self.upload(session, request)?
        } else {
            Self::download(session, request)?
        };
        let response = send(builder.timeout(std::time::Duration::from_secs(60))).await?;
        ensure!(response.status().is_success(), "transfer failed");
        if upload {
            let body = json!({"data":{"upload_id":id,"uploaded":true,"bytes":size}});
            return Ok(json!({"status":200,"type":"application/json","body":body.to_string()}));
        }
        Self::download_payload(session, response).await
    }

    async fn download_payload(session: &Session, response: reqwest::Response) -> Result<Value> {
        let (status, mime, bytes) = Self::body(response).await?;
        if mime.starts_with("application/json") {
            let envelope: Value = serde_json::from_slice(&bytes)?;
            if envelope["data"]["transfer"].is_object() {
                return Self::signed(session, &envelope["data"]).await;
            }
            check_public(&envelope)?;
        }
        Ok(payload(status, &mime, &bytes))
    }

    async fn body(mut response: reqwest::Response) -> Result<(u16, String, Vec<u8>)> {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= checklist_client_transport::FRAME_BYTES,
                "download too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let mime = response
            .headers()
            .get("content-type")
            .context("missing media type")?
            .to_str()?;
        Ok((response.status().as_u16(), mime.into(), bytes))
    }

    pub(crate) async fn signed(session: &Session, lease: &Value) -> Result<Value> {
        let transfer = &lease["transfer"];
        let url = transfer["url"].as_str().context("missing signed URL")?;
        let headers = transfer["headers"].as_object().context("missing grant")?;
        let range = headers.get("range").and_then(Value::as_str);
        let mut req = session.transport.build_download_request(url, range)?;
        let grant = headers
            .get("x-checklist-grant")
            .and_then(Value::as_str)
            .context("invalid grant")?;
        checklist_client_transport::command::canonical_id(grant)?;
        let mut value = reqwest::header::HeaderValue::from_str(grant)?;
        value.set_sensitive(true);
        req.headers_mut().insert("x-checklist-grant", value);
        let builder = RequestBuilder::from_parts(session.clients.object.clone(), req);
        let reply = send(builder.timeout(std::time::Duration::from_secs(60))).await?;
        let expected = if range.is_some() { 206 } else { 200 };
        ensure!(reply.status() == expected, "download refused");
        let (status, mime, bytes) = Self::body(reply).await?;
        verify_bytes(lease, range, &bytes)?;
        Ok(payload(status, &mime, &bytes))
    }

    fn download(session: &Session, request: Request) -> Result<RequestBuilder> {
        let range = request
            .headers()
            .get("range")
            .map(|h| h.to_str())
            .transpose()?;
        let path = request
            .url()
            .as_str()
            .strip_prefix(session.transport.origin())
            .context("transfer origin mismatch")?;
        let path = crate::runtime::native_path(path)?;
        let request = session
            .transport
            .build_scoped_download_request(&path, range)?;
        Ok(RequestBuilder::from_parts(
            session.clients.pooled.clone(),
            request,
        ))
    }
}

fn payload(status: u16, mime: &str, bytes: &[u8]) -> Value {
    json!({"status":status,"bytes_base64":STANDARD.encode(bytes),"type":mime})
}

pub fn verify_bytes(lease: &Value, range: Option<&str>, bytes: &[u8]) -> Result<()> {
    let length = lease["length"].as_u64().context("missing length")?;
    ensure!(
        length == bytes.len() as u64 && length > 0,
        "invalid transfer length"
    );
    let offset = lease["offset"].as_u64().context("missing offset")?;
    let end = offset.checked_add(length).context("invalid range")?;
    let size = lease["size"].as_u64().context("missing size")?;
    let digest = if let Some(range) = range {
        ensure!(
            end <= size && range == format!("bytes={offset}-{}", end - 1),
            "signed range mismatch"
        );
        &lease["chunk_sha256"]
    } else {
        ensure!(offset == 0 && length == size, "incomplete download");
        &lease["sha256"]
    };
    ensure!(
        digest == &Digest::hash(bytes).to_string(),
        "download digest mismatch"
    );
    Ok(())
}
