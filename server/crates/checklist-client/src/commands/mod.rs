//! Origin-bound HTTPS requests and explicit command admission.

mod http;
mod identity;
mod projection;

#[path = "../events/mod.rs"]
pub mod events;
#[path = "../mcp/mod.rs"]
pub mod mcp;

pub use checklist_domain::identity::{
    CODEX_HANDOFF_REPORT_CAPABILITY, ConversationProofTarget, Digest, MachineHost, MachinePlatform,
    encode_secret,
};
pub use identity::{
    Attestor, BrokerBinding, Enrollment, Installation, Machine, PendingConversationProof,
    validate_conversation_proof_reply,
};
pub use projection::Projection;

use checklist_domain::identity::Origin;
use http::read_command_reply;
pub(crate) use http::{
    check_encoding, media_type, read_issuer_reply, read_json, read_reply, read_success, send,
    with_json,
};
use reqwest::{
    Certificate, Client, Method, RequestBuilder, StatusCode, Url,
    header::{self, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

use crate::transport::Trust;

pub const DEFAULT_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";
pub const FRAME_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_COMMAND_ADMISSION_BYTES: usize = 512;
pub(crate) const REQUEST_TIME: Duration = Duration::from_secs(55);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(&'static str),
    Network,
    Http(StatusCode),
    Protocol(&'static str),
    Unknown(Uuid),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Protocol(message) => f.write_str(message),
            Self::Network => f.write_str("Checklist HTTPS connection failed"),
            Self::Http(status) => write!(f, "Checklist returned HTTP {status}"),
            Self::Unknown(id) => write!(f, "command {id} outcome unknown"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(crate) fn uncertain(&self) -> bool {
        matches!(self, Self::Network | Self::Protocol(_))
            || matches!(self, Self::Http(status) if status.is_server_error())
    }
}

/// One canonical HTTPS origin, one trust configuration and one connection pool.
#[derive(Clone)]
pub struct Server {
    origin: Url,
    client: Client,
}

impl Server {
    pub fn new(origin: &str, trust: Trust<'_>) -> Result<Self, Error> {
        let url = parse_origin(origin)?;
        let mut builder = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(55));
        if let Trust::PemRoots(pem) = trust {
            let invalid = Error::Invalid("invalid endpoint CA roots");
            if pem.len() > 1024 * 1024 {
                return Err(invalid);
            }
            let roots = Certificate::from_pem_bundle(pem).map_err(|_| invalid.clone())?;
            if roots.is_empty() {
                return Err(invalid);
            }
            builder = builder.tls_certs_only(roots);
        }
        let client = builder
            .build()
            .map_err(|_| Error::Invalid("could not configure endpoint TLS"))?;
        Ok(Self {
            origin: url,
            client,
        })
    }

    pub fn origin(&self) -> &str {
        self.origin.as_str().trim_end_matches('/')
    }

    pub(crate) fn request(&self, method: Method, segments: &[&str]) -> RequestBuilder {
        self.request_with_query(method, segments, &[])
    }

    fn request_with_query(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(String, String)],
    ) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .expect("validated HTTPS origin")
            .pop_if_empty()
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.client
            .request(method, url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-store")
    }

    /// Construct a direct MCP client only in a trusted context with an enrolled
    /// credential already bound to this origin. The CLI shim never uses this path.
    pub fn session(&self, credential_origin: &str, access: &str) -> Result<Session, Error> {
        self.check_origin(credential_origin)?;
        Ok(Session {
            server: self.clone(),
            access: bearer("agent", "access", access)?,
        })
    }

    pub(crate) fn check_origin(&self, origin: &str) -> Result<(), Error> {
        if self.origin() != origin {
            return Err(Error::Invalid("credential belongs to a different origin"));
        }
        Ok(())
    }
}

pub fn validate_origin(origin: &str) -> Result<(), Error> {
    parse_origin(origin).map(|_| ())
}

fn parse_origin(origin: &str) -> Result<Url, Error> {
    let invalid = Error::Invalid("expected a canonical HTTPS server origin");
    Origin::parse(origin).map_err(|_| invalid.clone())?;
    let url = Url::parse(origin).map_err(|_| invalid.clone())?;
    if url.origin().ascii_serialization() != origin {
        return Err(invalid);
    }
    Ok(url)
}

#[cfg(test)]
#[test]
fn default_origin_uses_direct_api_port() {
    let origin = parse_origin(DEFAULT_ORIGIN).unwrap();
    assert_eq!(origin.host_str(), Some("checklist.nalgrove.home.arpa"));
    assert_eq!(origin.port(), Some(8443));
}

pub(crate) fn bearer(audience: &str, kind: &str, value: &str) -> Result<HeaderValue, Error> {
    let mut fields = value.split('.');
    let invalid = Error::Invalid("invalid credential audience or format");
    if fields.next() != Some(audience) || fields.next() != Some(kind) {
        return Err(invalid);
    }
    let id = fields.next().ok_or_else(|| invalid.clone())?;
    canonical_id(id).map_err(|_| invalid.clone())?;
    let secret = fields.next().ok_or_else(|| invalid.clone())?;
    checklist_domain::identity::decode_secret::<32>(secret).map_err(|_| invalid.clone())?;
    if fields.next().is_some() {
        return Err(invalid);
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {value}")).map_err(|_| invalid)?;
    header.set_sensitive(true);
    Ok(header)
}

#[derive(Clone)]
pub struct Session {
    pub(crate) server: Server,
    pub(crate) access: HeaderValue,
}

impl Session {
    pub fn origin(&self) -> &str {
        self.server.origin()
    }

    pub(crate) fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        self.request_with_query(method, path, &[])
    }

    pub(crate) fn request_with_query(
        &self,
        method: Method,
        path: &[&str],
        query: &[(String, String)],
    ) -> RequestBuilder {
        self.server
            .request_with_query(method, path, query)
            .header(header::AUTHORIZATION, self.access.clone())
    }

    pub async fn admit(&self) -> Result<Admission, Error> {
        let admission: Admission = read_success(
            self.request(Method::POST, &["v1", "command-admissions"])
                .timeout(REQUEST_TIME),
        )
        .await?;
        if admission.command_id.get_version_num() != 4
            || admission.command_admission.is_empty()
            || admission.command_admission.len() > MAX_COMMAND_ADMISSION_BYTES
            || !admission
                .command_admission
                .bytes()
                .all(|b| b.is_ascii_graphic())
        {
            return Err(Error::Protocol("invalid server command admission"));
        }
        Ok(admission)
    }

    /// Prepare a new intent. Keep the returned value before sending, and reuse
    /// it for any replay. Status lookup by ID requires no admission proof.
    pub async fn prepare(&self, name: &str, args: Value) -> Result<PendingCommand<'_>, Error> {
        if name == "message_send" {
            self.prepare_with_body_id(name, args).await
        } else {
            self.prepare_command(name, args, false).await
        }
    }

    /// Prepare a typed route whose request schema defines a `command_id` field.
    pub async fn prepare_with_body_id(
        &self,
        name: &str,
        args: Value,
    ) -> Result<PendingCommand<'_>, Error> {
        self.prepare_command(name, args, true).await
    }

    async fn prepare_command(
        &self,
        name: &str,
        args: Value,
        id_in_body: bool,
    ) -> Result<PendingCommand<'_>, Error> {
        validate_name(name)?;
        if !args.is_object() || args.get("command_id").is_some() {
            return Err(Error::Invalid(
                "expected command arguments without a command ID",
            ));
        }
        Ok(PendingCommand {
            session: self,
            admission: self.admit().await?,
            name: name.to_owned(),
            args,
            id_in_body,
            sent: AtomicBool::new(false),
        })
    }

    pub async fn command_status(&self, id: &str) -> Result<Value, Error> {
        Uuid::parse_str(id).map_err(|_| Error::Invalid("invalid command UUID"))?;
        read_reply(self.request(Method::GET, &["v1", "commands", id])).await
    }

    pub async fn operation(
        &self,
        id: &str,
        project_id: Option<&str>,
        wait: Option<Duration>,
    ) -> Result<Value, Error> {
        read_reply(self.operation_request(id, project_id, wait)?).await
    }

    pub(crate) fn operation_request(
        &self,
        id: &str,
        project_id: Option<&str>,
        wait: Option<Duration>,
    ) -> Result<RequestBuilder, Error> {
        safe_segment(id)?;
        let mut path = vec!["v1", "operations", id];
        if wait.is_some() {
            path.push("wait");
        }
        let mut query = Vec::new();
        if let Some(project) = project_id {
            query.push(("project_id".into(), project.into()));
        }
        if let Some(wait) = wait {
            query.push((
                "wait_seconds".into(),
                wait.as_secs_f64().min(45.0).to_string(),
            ));
        }
        Ok(self.request_with_query(Method::GET, &path, &query))
    }

    pub async fn query(&self, name: &str, query: &[(String, String)]) -> Result<Value, Error> {
        validate_name(name)?;
        read_reply(self.request_with_query(Method::GET, &["v1", "queries", name], query)).await
    }
}

#[derive(Deserialize)]
pub struct Admission {
    pub command_id: Uuid,
    command_admission: String,
}

impl Admission {
    pub(crate) fn proof(&self) -> &str {
        &self.command_admission
    }
}

pub struct PendingCommand<'a> {
    session: &'a Session,
    admission: Admission,
    name: String,
    args: Value,
    id_in_body: bool,
    sent: AtomicBool,
}

impl PendingCommand<'_> {
    pub fn id(&self) -> Uuid {
        self.admission.command_id
    }

    pub async fn send(&self) -> Result<Value, Error> {
        let mut proof = HeaderValue::from_str(self.admission.proof())
            .map_err(|_| Error::Protocol("invalid server command admission"))?;
        proof.set_sensitive(true);
        let mut request = self
            .session
            .request(Method::POST, &["v1", "commands", &self.name])
            .header("checklist-command-admission", proof);
        let mut args = self.args.clone();
        if self.id_in_body {
            args["command_id"] = serde_json::json!(self.id());
        } else {
            request = request.header("checklist-command-id", self.id().to_string());
        }
        let request = with_json(request, &args)?;
        let replay = self.sent.swap(true, Ordering::Relaxed);
        match read_command_reply(request).await {
            Ok(value) if known_outcome(&value, self.id()).is_some() => Ok(value),
            Ok(value)
                if !replay && value.get("command_id").is_none() && value["error"].is_object() =>
            {
                Ok(value)
            }
            Err(Error::Http(status)) if !replay && !status.is_server_error() => {
                Err(Error::Http(status))
            }
            Err(Error::Invalid(reason)) if !replay => Err(Error::Invalid(reason)),
            _ => Err(Error::Unknown(self.id())),
        }
    }
}

pub(crate) fn known_outcome(value: &Value, command: Uuid) -> Option<&str> {
    if value["command_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(command)
    {
        return None;
    }
    match value["command_outcome"].as_str()? {
        outcome @ ("accepted" | "succeeded" | "committed" | "rejected" | "failed") => Some(outcome),
        _ => None,
    }
}

pub(crate) fn canonical_id(id: &str) -> Result<Uuid, Error> {
    let uuid = Uuid::parse_str(id).map_err(|_| Error::Invalid("invalid canonical UUID"))?;
    (uuid.to_string() == id)
        .then_some(uuid)
        .ok_or(Error::Invalid("invalid canonical UUID"))
}

pub(crate) fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 96
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(Error::Invalid("invalid Checklist command or query name"));
    }
    Ok(())
}

pub(super) fn safe_segment(segment: &str) -> Result<(), Error> {
    if segment.is_empty()
        || segment.len() > 512
        || !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid("invalid route identifier"));
    }
    Ok(())
}
