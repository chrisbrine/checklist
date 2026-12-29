//! Origin-bound HTTPS server and agent sessions: canonical origins, bearer credentials,
//! explicit command admission, query projections and scoped event streams (CL-686 split
//! from `checklist-client`).

pub mod attachment_receipt;
pub mod broker_catalog;
pub mod events;
pub mod integration_stdin;
pub mod open_command;
pub mod process;
mod projection;
pub mod shim_protocol;
pub mod source_receipt;

pub use integration_stdin::{
    ParsedIntegrationStdin, StagedIntegrationStdin, channel_verification_error,
    execute_integration_stdin,
};
pub use projection::Projection;

use checklist_client_transport::command::{
    Admission, CommandRequest, canonical_id, safe_segment, validate_name,
};
use checklist_client_transport::http::{Clients, origin_request, read_reply, read_success};
use checklist_client_transport::{Error, health::Trust};
use checklist_domain::identity::Origin;
use reqwest::{
    Method, RequestBuilder, Url,
    header::{self, HeaderValue},
};
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

pub const DEFAULT_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";
/// Broker-private JSON-RPC method for CLI `--token-stdin` credential staging and connect/edit (`CL-751`).
pub const INTEGRATION_STDIN_METHOD: &str = "checklist/integration_stdin";

/// Overwrite sensitive bytes in memory using volatile writes and a compiler fence.
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrite and clear a sensitive `String` in place.
pub fn zeroize_string(secret: &mut String) {
    let mut owned = std::mem::take(secret).into_bytes();
    zeroize_bytes(&mut owned);
}

/// One canonical HTTPS origin and trust configuration.
#[derive(Clone)]
pub struct Server {
    origin: Url,
    clients: Clients,
}

impl Server {
    pub fn new(origin: &str, trust: Trust<'_>) -> Result<Self, Error> {
        let url = parse_origin(origin)?;
        Self::with_clients(url, trust, true)
    }

    fn with_clients(origin: Url, trust: Trust<'_>, https_only: bool) -> Result<Self, Error> {
        let clients = Clients::new(&trust, https_only)?;
        Ok(Self { origin, clients })
    }

    pub fn origin(&self) -> &str {
        self.origin.as_str().trim_end_matches('/')
    }

    pub fn request(&self, method: Method, segments: &[&str]) -> RequestBuilder {
        self.request_with_query(method, segments, &[])
    }

    /// A new connection for a POST that must never be sent twice (CL-708).
    pub fn single_use_request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        origin_request(&self.clients.single_use, &self.origin, method, path, &[])
    }

    fn request_with_query(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(String, String)],
    ) -> RequestBuilder {
        origin_request(&self.clients.pooled, &self.origin, method, segments, query)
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

    pub fn check_origin(&self, origin: &str) -> Result<(), Error> {
        if self.origin() != origin {
            return Err(Error::Invalid("credential belongs to a different origin"));
        }
        Ok(())
    }

    /// The parsed origin, for comparing a signed transfer URL with this server.
    pub fn url(&self) -> &Url {
        &self.origin
    }

    /// The pooled, object and single-use HTTP clients bound to this origin.
    pub fn clients(&self) -> &Clients {
        &self.clients
    }

    /// A plain-HTTP loopback server for client tests; production builds require HTTPS.
    #[cfg(feature = "difftest-fixture")]
    pub fn loopback_fixture(origin: Url) -> Result<Self, Error> {
        Self::with_clients(origin, Trust::Platform, false)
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

/// Validate an `<audience>.<kind>.<id>.<secret>` credential and wrap it as a sensitive
/// `Bearer` header.
pub fn bearer(audience: &str, kind: &str, value: &str) -> Result<HeaderValue, Error> {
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
    server: Server,
    access: HeaderValue,
}

impl Session {
    pub fn origin(&self) -> &str {
        self.server.origin()
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// A session with an arbitrary authorization header for client tests.
    #[cfg(feature = "difftest-fixture")]
    pub fn fixture(server: Server, access: HeaderValue) -> Self {
        Self { server, access }
    }

    pub fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        self.request_with_query(method, path, &[])
    }

    /// A new non-pooled connection with this session's bearer credential (for non-repeatable POSTs).
    pub fn single_use_request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        self.server
            .single_use_request(method, path)
            .header(header::AUTHORIZATION, self.access.clone())
    }

    pub fn request_with_query(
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
        checklist_client_transport::command::admit(
            self.request(Method::POST, &["v1", "command-admissions"]),
        )
        .await
    }

    pub async fn admit_file_scopes(
        &self,
        lookup: Option<&checklist_domain::authority::FileScopeLookup>,
    ) -> Result<Admission, Error> {
        use checklist_domain::authority::FileScopeLookup;
        let mut body = serde_json::json!({"file_scope":true});
        match lookup {
            Some(FileScopeLookup::Batch(batch)) => body["batch_claim"] = serde_json::json!(batch),
            Some(FileScopeLookup::Transfer(transfer)) => {
                body["transfer_accept"] = serde_json::json!(transfer);
            }
            None => {}
        }
        let request = checklist_client_transport::http::with_json(
            self.request(Method::POST, &["v1", "command-admissions"]),
            &body,
        )?;
        checklist_client_transport::command::admit(request).await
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

    /// Send an admitted command; replay with the same request and admission.
    pub async fn send_command(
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

    /// Read one ticket by its internal ID or its key, with the attempt that can capture sources.
    pub async fn ticket(&self, project: &str, ticket: &str) -> Result<Value, Error> {
        let path = ["v1", "projects", project, "tickets", ticket];
        let query = [("source_attempt".into(), "true".into())];
        read_success(self.request_with_query(Method::GET, &path, &query)).await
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

    pub fn operation_request(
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
