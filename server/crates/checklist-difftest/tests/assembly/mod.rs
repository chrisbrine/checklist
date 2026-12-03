mod launch;
pub mod operation_wait;
pub mod reference;

use crate::identity_fixture::{Fixture, Key, command_digest, machine_approval, native_binding};
use checklist_client::{commands, transport::Trust};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, Envelope, MachineApproval, Permission,
};
use checklist_store::identity::Credentials;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::Once,
};
use uuid::Uuid;

/// Launch the shipping executable in a separate, disposable database. Test
/// enrollment uses the same verifier as the identity component fixture.
pub struct Assembly {
    pub db: Fixture,
    pub directory: PathBuf,
    pub origin: String,
    pub transfer_origin: String,
    client: Client,
    ca: String,
    server_command: Command,
    operator_origin: String,
    child: ServerProcess,
    _edge: EdgeTask,
}

impl Assembly {
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        assert!(path.starts_with('/') && !path.starts_with("//"));
        self.client
            .request(method, format!("{}{path}", self.origin))
    }

    pub fn get(&self, path: &str, caller: &Credentials) -> RequestBuilder {
        self.request(Method::GET, path)
            .bearer_auth(&caller.access_token)
    }

    pub fn get_query<K: AsRef<str>, V: AsRef<str>>(
        &self,
        path: &str,
        caller: &Credentials,
        fields: &[(K, V)],
    ) -> RequestBuilder {
        assert!(path.starts_with('/') && !path.starts_with("//"));
        let mut url = Url::parse(&format!("{}{path}", self.origin)).expect("fixture URL");
        if !fields.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(fields.iter().map(|(k, v)| (k.as_ref(), v.as_ref())));
        }
        self.client.get(url).bearer_auth(&caller.access_token)
    }

    pub fn transfer(&self, method: Method, grant: &Value) -> RequestBuilder {
        let url =
            Url::parse(grant["url"].as_str().expect("transfer URL")).expect("valid transfer URL");
        assert!(
            url.origin().ascii_serialization() == self.transfer_origin,
            "transfer capability must target the disposable edge origin"
        );
        let mut request = self.client.request(method, url);
        for (name, value) in grant["headers"].as_object().expect("transfer headers") {
            request = request.header(
                name.as_str(),
                value.as_str().expect("ASCII transfer header"),
            );
        }
        request
    }

    pub fn ca_pem(&self) -> &[u8] {
        self.ca.as_bytes()
    }

    pub fn command_client(&self) -> commands::Server {
        commands::Server::new(&self.origin, Trust::PemRoots(self.ca.as_bytes()))
            .expect("assembled HTTPS with explicit trust")
    }

    pub fn session(&self, caller: &Credentials) -> commands::Session {
        self.command_client()
            .session(&self.origin, &caller.access_token)
            .expect("origin-bound client session")
    }

    pub async fn machine(&self, capabilities: &[&str]) -> (Key, Credentials) {
        self.approve_machine("3i-machine", None, capabilities).await
    }

    pub async fn approve_machine(
        &self,
        key_id: &str,
        project: Option<&str>,
        capabilities: &[&str],
    ) -> (Key, Credentials) {
        self.approve_machine_with_scope(key_id, project, capabilities, None)
            .await
    }

    pub async fn approve_machine_with_scope(
        &self,
        key_id: &str,
        project: Option<&str>,
        capabilities: &[&str],
        binding_scope: Option<&str>,
    ) -> (Key, Credentials) {
        let mut machine = machine_approval(Permission::Write);
        if let Some(project) = project {
            let workspace = &mut machine.workspaces[0];
            workspace.project_id = project.to_owned();
            workspace.id = format!("workspace-{project}");
        }
        machine.workspaces[0].capabilities = capabilities.iter().map(|cap| (*cap).into()).collect();
        if let Some(scope) = binding_scope {
            machine.workspaces[0].binding_scope = scope.to_owned();
        }
        self.pair_machine_with_approval(key_id, machine).await
    }

    pub async fn pair_machine_with_approval(
        &self,
        key_id: &str,
        machine: MachineApproval,
    ) -> (Key, Credentials) {
        let key = Key::new();
        let credentials = self.db.enroll_approved_machine(key_id, &key, machine).await;
        (key, credentials)
    }

    pub async fn enroll(
        &self,
        machine: &Credentials,
        key: &Key,
        binding: &BrokerBinding,
    ) -> Credentials {
        let (_, challenge) = json_response(
            self.request(Method::POST, "/v1/auth/agents/challenge")
                .bearer_auth(&machine.access_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_string(binding).unwrap()),
            StatusCode::OK,
        )
        .await;
        let mut envelope: Envelope =
            serde_json::from_value(challenge["data"].clone()).expect("broker challenge envelope");
        envelope.command_id = Uuid::new_v4();
        let (_, result) = json_response(
            self.agent_finish(machine, key, binding, &envelope),
            StatusCode::OK,
        )
        .await;
        let data = &result["data"];
        let field = |name: &str| {
            data[name]
                .as_str()
                .expect("agent credential field")
                .to_owned()
        };
        assert_eq!(data["audience"], "agent");
        Credentials {
            issuer_id: field("issuer_id"),
            issuer_generation: field("issuer_generation"),
            audience: Audience::Agent,
            access_token: field("access_token"),
            refresh_token: field("refresh_token"),
            expires_in: u16::try_from(data["expires_in"].as_u64().expect("agent token expiry"))
                .unwrap(),
        }
    }

    pub fn agent_finish(
        &self,
        machine: &Credentials,
        key: &Key,
        binding: &BrokerBinding,
        envelope: &Envelope,
    ) -> RequestBuilder {
        self.request(Method::POST, "/v1/auth/agents/enroll")
            .bearer_auth(&machine.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({
                    "challenge_id":envelope.challenge_id, "command_id":envelope.command_id,
                    "binding":binding, "signature":key.wire_signature(envelope),
                })
                .to_string(),
            )
    }

    pub async fn revoke(&self, caller: &Credentials, project: Option<&str>) {
        let (template, path, args) = match project {
            Some(project) => (
                "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
                format!("/v1/auth/project-grants/{project}/{}", caller.issuer_id) + "/revoke",
                json!({"project_id":project,"issuer_id":caller.issuer_id}),
            ),
            None => (
                "POST /v1/auth/issuers/{id}/revoke",
                format!("/v1/auth/issuers/{}/revoke", caller.issuer_id),
                json!({"issuer_id":caller.issuer_id}),
            ),
        };
        let owner = &self.db.owner;
        let admission = self.mint(owner).await;
        let envelope = self
            .owner_headers(template, project, &args, &admission)
            .await;
        let request = self
            .request(Method::POST, &path)
            .bearer_auth(&owner.access_token)
            .header("Checklist-Command-Id", admission.id.to_string())
            .header("Checklist-Command-Admission", &admission.proof);
        json_response(
            sign(request, owner, &envelope, &self.db.owner_key),
            StatusCode::OK,
        )
        .await;
    }

    pub async fn mint(&self, caller: &Credentials) -> Admission {
        let (headers, data) = json_response(
            self.request(Method::POST, "/v1/command-admissions")
                .bearer_auth(&caller.access_token),
            StatusCode::OK,
        )
        .await;
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let id = Uuid::parse_str(data["command_id"].as_str().expect("minted command ID"))
            .expect("canonical command UUID");
        assert_eq!(id.get_version_num(), 4);
        let proof = data["command_admission"].as_str().expect("admission proof");
        assert!(!proof.is_empty() && proof.len() <= 512);
        Admission {
            id,
            proof: proof.to_owned(),
        }
    }

    pub async fn terminal(
        &self,
        caller: &Credentials,
        project: Option<&str>,
        reply: Response,
    ) -> (StatusCode, Value) {
        let status = reply.status();
        let (_, body) = response_json(reply, status).await;
        if status != StatusCode::ACCEPTED {
            return (status, body);
        }
        let terminal = self.wait_for_terminal(caller, project, &body).await;
        let status = if terminal["error"].is_null() {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        (status, terminal)
    }

    pub async fn wait_operation(
        &self,
        caller: &Credentials,
        operation: &str,
        project: Option<&str>,
        seconds: &str,
    ) -> (StatusCode, Value) {
        let mut query = vec![("wait_seconds", seconds)];
        if let Some(project) = project {
            query.push(("project_id", project));
        }
        let response = self
            .get_query(&format!("/v1/operations/{operation}/wait"), caller, &query)
            .send()
            .await
            .unwrap_or_else(|_| operation_wait::no_error_code());
        let status = response.status();
        let body = serde_json::from_slice(&response_bytes(response).await)
            .unwrap_or_else(|_| operation_wait::no_error_code());
        (status, body)
    }

    pub async fn owner_headers(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        admission: &Admission,
    ) -> Envelope {
        self.owner_headers_for_id(method, project, args, admission.id)
            .await
    }

    pub async fn owner_headers_for_id(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        id: Uuid,
    ) -> Envelope {
        let (_, reply) = json_response(
            self.request(Method::POST, "/v1/auth/owner/challenges")
                .bearer_auth(&self.db.owner.access_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(
                    json!({
                        "method": method, "project_id": project, "command_id": id,
                        "payload_sha256": command_digest(method, project, args),
                    })
                    .to_string(),
                ),
            StatusCode::OK,
        )
        .await;
        serde_json::from_value(reply["data"].clone()).expect("exact owner challenge")
    }

    pub async fn owner_command(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Response {
        let admission = self.mint(&self.db.owner).await;
        let proof = self.owner_headers(method, project, args, &admission).await;
        send(sign(
            self.command(method, project, args, &self.db.owner, &admission),
            &self.db.owner,
            &proof,
            &self.db.owner_key,
        ))
        .await
    }

    pub fn command(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        caller: &Credentials,
        admission: &Admission,
    ) -> RequestBuilder {
        self.command_with_proof(
            method,
            project,
            args,
            caller,
            (admission.id, Some(&admission.proof)),
        )
    }

    pub fn command_with_proof(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        caller: &Credentials,
        admission: (Uuid, Option<&str>),
    ) -> RequestBuilder {
        let (id, proof) = admission;
        let mut body = args.clone();
        assert!(body.is_object());
        let validator = body.as_object_mut().unwrap().remove("if_match");
        body["command_id"] = json!(id);
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        let request = self
            .request(Method::POST, &format!("/v1/commands/{method}"))
            .bearer_auth(&caller.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        let request = if let Some(proof) = proof {
            request.header("Checklist-Command-Admission", proof)
        } else {
            request
        };
        if let Some(tag) = validator {
            request.header(header::IF_MATCH, tag.as_str().expect("validator string"))
        } else {
            request
        }
    }
}

pub fn binding(role: &str, conversation: &str, capabilities: &[&str]) -> BrokerBinding {
    let mut binding = native_binding();
    binding.conversation = conversation.into();
    binding.native_installation = format!("3i-{conversation}");
    binding.roles = [role.to_owned()].into();
    binding.capabilities = capabilities.iter().map(|cap| (*cap).into()).collect();
    binding
}

struct ServerProcess(Child);

impl ServerProcess {
    fn stop(&mut self) -> std::io::Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0.kill()?;
            self.0.wait()?;
        }
        Ok(())
    }
}

struct EdgeTask(tokio::task::JoinHandle<()>);

impl Drop for EdgeTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub struct Admission {
    pub id: Uuid,
    pub proof: String,
}

pub fn sign(
    request: RequestBuilder,
    caller: &Credentials,
    envelope: &Envelope,
    key: &Key,
) -> RequestBuilder {
    request
        .header("Checklist-Device-Id", &caller.issuer_id)
        .header("Checklist-Challenge-Id", envelope.challenge_id.to_string())
        .header("Checklist-Signature", key.wire_signature(envelope))
}

pub async fn send(request: RequestBuilder) -> Response {
    transport_result(request.send().await)
}

fn transport_result<T>(result: Result<T, reqwest::Error>) -> T {
    result.unwrap_or_else(|error| {
        let route = error.url().map_or("/{route}", route_template);
        let io_kind = std::iter::successors(error.source(), |&source| source.source())
            .find_map(|source| source.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        let (connect, timeout) = (error.is_connect(), error.is_timeout());
        panic!("{route}: disposable 3I transport error (connect={connect}, timeout={timeout}, io={io_kind:?})");
    })
}

fn route_template(url: &Url) -> &'static str {
    let path = url.path();
    if path.starts_with("/v1/operations/") && path.ends_with("/wait") {
        return operation_wait::ROUTE;
    }
    "/{route}"
}

pub async fn json_response(
    request: RequestBuilder,
    status: StatusCode,
) -> (header::HeaderMap, Value) {
    response_json(send(request).await, status).await
}

pub async fn response_json(reply: Response, status: StatusCode) -> (header::HeaderMap, Value) {
    let actual = reply.status();
    let path = route_template(reply.url());
    let headers = reply.headers().clone();
    let bytes = response_bytes(reply).await;
    let value: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("{path} returned non-JSON HTTP {actual}"));
    assert_eq!(
        actual,
        status,
        "{path}: {}",
        value["error"]["code"].as_str().unwrap_or("no-code")
    );
    (headers, value)
}

pub async fn response_bytes(mut reply: Response) -> Vec<u8> {
    let path = route_template(reply.url());
    let limit = commands::FRAME_BYTES;
    let too_large = || {
        if path == operation_wait::ROUTE {
            operation_wait::no_error_code();
        }
        panic!("{path}: response exceeds {limit} bytes");
    };
    if reply.content_length().is_some_and(|n| n > limit as u64) {
        too_large();
    }
    let mut bytes = Vec::new();
    loop {
        let read = reply.chunk().await;
        if path == operation_wait::ROUTE && read.is_err() {
            operation_wait::no_error_code();
        }
        let Some(chunk) = transport_result(read) else {
            return bytes;
        };
        if chunk.len() > limit - bytes.len() {
            too_large();
        }
        bytes.extend_from_slice(&chunk);
    }
}

fn required_path(variable: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{variable} is required for the assembled 3I gate"))
}

fn report_binary(binary: &Path) {
    static PRINT: Once = Once::new();
    PRINT.call_once(|| {
        let mut file = fs::File::open(binary).expect("open assembled executable for evidence");
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buffer = [0; 64 * 1024];
        loop {
            let read = file.read(&mut buffer).expect("hash assembled executable");
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        let digest = Digest::from_slice(digest.finish().as_ref()).unwrap();
        println!("3I assembled executable SHA-256 {digest}");
    });
}

fn put(directory: &Path, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = directory.join(name);
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .expect("open disposable fixture file")
        .write_all(content.as_ref())
        .expect("write disposable fixture file");
    path
}
