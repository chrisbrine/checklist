//! Origin-bound HTTPS requests and explicit command admission.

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

use checklist_client_transport::command::CommandRequest;
use checklist_client_transport::command::safe_segment;
pub(crate) use checklist_client_transport::command::{canonical_id, known_outcome, validate_name};
pub(crate) use checklist_client_transport::http::{
    read_issuer_reply, read_reply, read_success, send, with_json,
};
use checklist_domain::identity::Origin;
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Url,
    header::{self, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

use crate::transport::Trust;

pub const DEFAULT_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";
pub(crate) use checklist_client_transport::REQUEST_TIME;
pub use checklist_client_transport::{Error, FRAME_BYTES};
pub(crate) const MAX_COMMAND_ADMISSION_BYTES: usize = 512;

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
            request: CommandRequest::new(args, id_in_body),
        })
    }

    async fn send_command(
        &self,
        name: &str,
        request: &CommandRequest,
        admission: &Admission,
    ) -> Result<Value, Error> {
        request
            .send(
                self.request(Method::POST, &["v1", "commands", name]),
                admission.command_id,
                admission.proof(),
            )
            .await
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
    request: CommandRequest,
}

impl PendingCommand<'_> {
    pub fn id(&self) -> Uuid {
        self.admission.command_id
    }

    pub async fn send(&self) -> Result<Value, Error> {
        self.session
            .send_command(&self.name, &self.request, &self.admission)
            .await
    }
}
