//! Origin-bound HTTPS requests and explicit command admission.

mod identity;

#[path = "../events/mod.rs"]
pub mod events;
#[path = "../mcp/mod.rs"]
pub mod mcp;

pub use checklist_domain::identity::{Digest, encode_secret};
pub use identity::{Attestor, BrokerBinding, Enrollment, Installation, Machine};

use checklist_domain::identity::Origin;
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url,
    header::{self, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

use crate::transport::Trust;

pub const DEFAULT_ORIGIN: &str = "https://checklist.nalgrove.home.arpa";
pub const FRAME_BYTES: usize = 8 * 1024 * 1024;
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
            || admission.command_admission.len() > 512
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
        self.prepare_command(name, args, name == "message_send")
            .await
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
        read_reply(self.request_with_query(Method::GET, &path, &query)).await
    }

    pub async fn query(&self, name: &str, query: &[(String, String)]) -> Result<Value, Error> {
        validate_name(name)?;
        read_reply(self.request_with_query(Method::GET, &["v1", "queries", name], query)).await
    }

    /// Keep one representation and its validator within the original session and query.
    pub fn projection<'a>(
        &'a self,
        name: &'a str,
        query: &'a [(String, String)],
    ) -> Result<Projection<'a>, Error> {
        validate_name(name)?;
        Ok(Projection {
            session: self,
            name,
            query,
            snapshot: None,
        })
    }
}

pub struct Projection<'a> {
    session: &'a Session,
    name: &'a str,
    query: &'a [(String, String)],
    snapshot: Option<(HeaderValue, Value)>,
}

impl Projection<'_> {
    pub fn invalidate(&mut self) {
        self.snapshot = None;
    }

    /// Returns the current representation. Only a private revalidatable response
    /// with a strong opaque ETag can be saved for the next conditional request.
    pub async fn refresh(&mut self) -> Result<Value, Error> {
        let mut request = self
            .session
            .request_with_query(Method::GET, &["v1", "queries", self.name], self.query)
            .timeout(REQUEST_TIME);
        if let Some((tag, _)) = &self.snapshot {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let response = send(request).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            let (tag, value) = self
                .snapshot
                .take()
                .ok_or(Error::Protocol("304 without an authorized snapshot"))?;
            if !cacheable(&response) || response.headers().get(header::ETAG) != Some(&tag) {
                return Err(Error::Protocol("304 validator or cache policy changed"));
            }
            self.snapshot = Some((tag, value.clone()));
            return Ok(value);
        }
        if !response.status().is_success() {
            if !response.status().is_server_error() {
                self.invalidate();
            }
            return Err(Error::Http(response.status()));
        }
        self.invalidate();
        let tag = response
            .headers()
            .get(header::ETAG)
            .filter(|tag| strong_tag(tag) && cacheable(&response))
            .cloned();
        let value = read_json(response).await?;
        if let Some(tag) = tag {
            self.snapshot = Some((tag, value.clone()));
        }
        Ok(value)
    }
}

fn strong_tag(tag: &HeaderValue) -> bool {
    let bytes = tag.as_bytes();
    bytes.len() > 2
        && bytes.len() <= 1024
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|&b| b.is_ascii_graphic() && b != b'"')
        && bytes[1..bytes.len() - 1]
            .iter()
            .any(|b| !b.is_ascii_digit())
}

fn cacheable(response: &Response) -> bool {
    let mut private = false;
    let mut revalidate = false;
    for header in response.headers().get_all(header::CACHE_CONTROL) {
        let Ok(directives) = header.to_str() else {
            return false;
        };
        for directive in directives.split(',').map(str::trim) {
            if directive.eq_ignore_ascii_case("no-store") {
                return false;
            }
            private |= directive.eq_ignore_ascii_case("private");
            revalidate |= directive.eq_ignore_ascii_case("no-cache");
        }
    }
    private && revalidate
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

pub(crate) fn with_json(request: RequestBuilder, value: &Value) -> Result<RequestBuilder, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Invalid("invalid JSON request"))?;
    if bytes.len() > FRAME_BYTES {
        return Err(Error::Invalid("JSON request exceeds the frame limit"));
    }
    Ok(request
        .header(header::CONTENT_TYPE, "application/json")
        .body(bytes))
}

pub(crate) async fn send(request: RequestBuilder) -> Result<Response, Error> {
    let (client, request) = request.build_split();
    let request = request.map_err(|_| Error::Invalid("invalid HTTPS request"))?;
    if request.url().as_str().len() > 16 * 1024 {
        return Err(Error::Invalid("request URL exceeds the limit"));
    }
    client.execute(request).await.map_err(|_| Error::Network)
}

pub(crate) fn media_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

pub(crate) fn check_encoding(response: &Response) -> Result<(), Error> {
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| value != "identity")
    {
        return Err(Error::Protocol("compressed Checklist response refused"));
    }
    Ok(())
}

pub(crate) async fn read_json(mut response: Response) -> Result<Value, Error> {
    check_encoding(&response)?;
    if !media_type(&response, "application/json") {
        return Err(Error::Protocol("expected a JSON response"));
    }
    if response
        .content_length()
        .is_some_and(|len| len > FRAME_BYTES as u64)
    {
        return Err(Error::Protocol("response exceeds the frame limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
        if chunk.len() > FRAME_BYTES - bytes.len() {
            return Err(Error::Protocol("response exceeds the frame limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Protocol("invalid JSON response"))
}

async fn read_command_reply(request: RequestBuilder) -> Result<Value, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    let status = response.status();
    if status.is_server_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return Err(Error::Http(status));
    }
    reply_value(response).await
}

pub(crate) async fn read_reply(request: RequestBuilder) -> Result<Value, Error> {
    reply_value(send(request.timeout(REQUEST_TIME)).await?).await
}

async fn reply_value(response: Response) -> Result<Value, Error> {
    let status = response.status();
    if status.is_success() {
        return read_json(response).await;
    }
    if status.is_redirection() || !media_type(&response, "application/json") {
        return Err(Error::Http(status));
    }
    // Preserve typed outcomes for callers, including refusal receipts.
    let value = read_json(response).await?;
    if value.get("error").is_none() {
        return Err(Error::Http(status));
    }
    Ok(value)
}

pub(crate) async fn read_success<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    if !response.status().is_success() {
        return Err(Error::Http(response.status()));
    }
    let mut value = read_json(response).await?;
    let data = value.get_mut("data").map(Value::take).unwrap_or(value);
    serde_json::from_value(data).map_err(|_| Error::Protocol("invalid Checklist success envelope"))
}
